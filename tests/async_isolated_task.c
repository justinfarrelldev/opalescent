/* Exercise the generated ABI against a real scheduler, child and codec. */
#if defined(PROCESS_TASK_PROVIDER)
#include "../runtime/opal_isolated_value.h"
const uint8_t provider_tags[] = {OPAL_ISOLATED_TEXT};
const char provider_text[] = "module é🙂";
const char provider_error[] = "ParseError";
#else
#include "../runtime/opal_portability.h"
#include "../runtime/opal_error.c"
#include "../runtime/opal_io.c"
#include "../runtime/opal_fs.c"
#define OPAL_ASYNC_OUTPUT 1
#include "../runtime/opal_async.c"
#include "../runtime/opal_async_output.c"
#include "../runtime/opal_isolated_posix.h"
#include "../runtime/opal_isolated_value_impl.h"
#include "../runtime/opal_isolated_task.h"
#include <assert.h>
#include <sched.h>
#include <stdatomic.h>

static pthread_t owner_thread;
static atomic_uint launches, blocked_launches;
static atomic_bool fail_launch, hold_launches, ready;
static bool deadline_clock;

int __real_posix_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *,
    const posix_spawnattr_t *, char *const[], char *const[]);
int __wrap_posix_spawn(pid_t *pid, const char *image, const posix_spawn_file_actions_t *actions,
    const posix_spawnattr_t *attrs, char *const args[], char *const env[]) {
    assert(!pthread_equal(pthread_self(), owner_thread) && !strcmp(image, "/proc/self/exe"));
    atomic_fetch_add(&launches, 1);
    if (atomic_load(&hold_launches)) {
        atomic_fetch_add(&blocked_launches, 1);
        while (atomic_load(&hold_launches)) sched_yield();
    }
    if (atomic_exchange(&fail_launch, false)) return ENOENT;
    return __real_posix_spawn(pid, image, actions, attrs, args, env);
}

int __real_clock_gettime(clockid_t, struct timespec *);
int __wrap_clock_gettime(clockid_t clock, struct timespec *now) {
    /* A loaded test must not kill the cooperative child during grace. */
    if (clock == CLOCK_MONOTONIC) {
        if (!pthread_equal(pthread_self(), owner_thread)) {
            *now = (struct timespec){0};
            return 0;
        }
        if (deadline_clock) {
            if (!atomic_load(&ready)) *now = (struct timespec){.tv_sec = 1};
            else {
                /* Expire the deadline at readiness, then let drain timers
                 * continue advancing while the stopped child replies. */
                if (__real_clock_gettime(clock, now)) return -1;
                now->tv_sec += 2;
            }
            return 0;
        }
    }
    return __real_clock_gettime(clock, now);
}

ssize_t __real_recv(int, void *, size_t, int);
ssize_t __wrap_recv(int fd, void *bytes, size_t size, int flags) {
    ssize_t got = __real_recv(fd, bytes, size, flags);
    if ((flags & MSG_TRUNC) && got == 1 && *(uint8_t *)bytes == 0) atomic_store(&ready, true);
    return got;
}

enum { CHILD_ECHO = 1, CHILD_WORD, CHILD_UNIT, CHILD_ERROR, CHILD_LATE,
       CHILD_MALFORMED, CHILD_TRAILING, CHILD_ABNORMAL };

static void reply_error(OpalIsolatedChild *child) {
    uint8_t packet[256];
    uint64_t size;
    assert(opal_isolated_error_encode("invalid digit", "ParseError", packet, sizeof(packet), &size));
    assert(opal_isolated_child_reply(child, OPAL_ISOLATED_APPLICATION_ERROR, packet, size));
}

static void dispatch(OpalIsolatedChild *child, uint32_t entry, const uint8_t *bytes, size_t size) {
    const uint8_t echo_args[] = {OPAL_ISOLATED_TEXT};
    const uint8_t word_args[] = {OPAL_ISOLATED_BOOL, OPAL_ISOLATED_I32};
    uint64_t words[2] = {0};
    char *texts[2] = {0};
    if (entry == CHILD_ERROR || entry == CHILD_ABNORMAL || entry == CHILD_LATE) {
        if (entry == CHILD_LATE) {
            const uint8_t marker = 0;
            assert(opal_isolated_child_diagnostic(child, &marker, 1));
            struct pollfd stop = {OPAL_ISOLATED_CHILD_DATA, POLLIN, 0};
            assert(poll(&stop, 1, 3000) == 1 && opal_isolated_child_stopping(child));
        }
        reply_error(child);
        if (entry == CHILD_ABNORMAL) {
            assert(!shutdown(OPAL_ISOLATED_CHILD_DATA, SHUT_WR));
            _Exit(9);
        }
        return;
    }
    uint8_t tag = OPAL_ISOLATED_VOID;
    if (entry == CHILD_ECHO) {
        assert(opal_isolated_values_decode(bytes, size, echo_args, 1, words, texts));
        tag = OPAL_ISOLATED_TEXT;
    } else if (entry == CHILD_WORD) {
        assert(opal_isolated_values_decode(bytes, size, word_args, 2, words, texts));
        words[0] = words[0] ? words[1] : 0;
        tag = OPAL_ISOLATED_I32;
    } else {
        assert(!size);
        if (entry == CHILD_MALFORMED) tag = OPAL_ISOLATED_I32;
    }
    uint8_t packet[256];
    uint64_t result_size;
    assert(opal_isolated_values_encode(&tag, words, (const char *const *)texts, 1, packet,
        sizeof(packet), &result_size));
    assert(opal_isolated_child_reply(child, OPAL_ISOLATED_SUCCESS, packet, result_size));
    if (entry == CHILD_TRAILING) assert(send(OPAL_ISOLATED_CHILD_DATA, "!", 1, MSG_NOSIGNAL) == 1);
    opal_string_release(texts[0]);
}

static void run(OpalAsyncTask *root) {
    OpalIsolatedTaskScope scope;
    opal_isolated_task_enter(&scope);
    opal_async_run(root);
    opal_isolated_task_leave(&scope);
}

static void expect_error(OpalAsyncTask *task, const char *expected, const char *late) {
    run(task);
    OpalAsyncVoidResult *result = opal_async_take(task);
    assert(!result->value && result->error && !strcmp(result->error, expected));
    if (late) {
        FsStringResult note = error_suppressed_at(result->error, 0);
        assert(!note.error && !strcmp(note.value, late));
        opal_string_release(note.value);
    }
    opal_string_release((char *)result->error);
    opal_async_release(task);
}

static void expect_echo(OpalAsyncTask *task, const char *expected) {
    run(task);
    OpalAsyncVoidResult *result = opal_async_take(task);
    assert(!result->error && !strcmp(result->value, expected));
    opal_string_release(result->value);
    opal_async_release(task);
}

static void captures(const char *image) {
    void *module = dlopen(image, RTLD_NOW | RTLD_LOCAL);
    assert(module);
    OpalAsyncTask *text = opal_std_process_new(CHILD_ECHO, dlsym(module, "provider_tags"), 1, OPAL_ISOLATED_TEXT, NULL);
    opal_std_process_text(text, 0, dlsym(module, "provider_text"));
    OpalAsyncTask *error = opal_std_process_new(CHILD_ERROR, NULL, 0, OPAL_ISOLATED_VOID, dlsym(module, "provider_error"));
    assert(!dlclose(module));
    expect_echo(text, "module é🙂");
    assert(!dlopen(image, RTLD_NOW | RTLD_NOLOAD));
    expect_error(error, "invalid digit", NULL);

    uint8_t tags[] = {OPAL_ISOLATED_BOOL, OPAL_ISOLATED_I32};
    OpalAsyncTask *word = opal_std_process_new(CHILD_WORD, tags, 2, OPAL_ISOLATED_I32, NULL);
    memset(tags, 0, sizeof(tags));
    opal_std_process_word(word, 0, 1);
    opal_std_process_word(word, 1, (uint32_t)-1234);
    run(word);
    OpalAsyncVoidResult *result = opal_async_take(word);
    int32_t value;
    memcpy(&value, &result->value, sizeof(value));
    assert(!result->error && value == -1234);
    opal_async_release(word);
}

static void unexpected_disposal(void *packet) { (void)packet; abort(); }

enum { EXPLICIT, INHERITED, SUPERVISED };
typedef struct { OpalAsyncTask *child; int mode; bool waiting; } Parent;
static int32_t stop_job(void *data) {
    Parent *parent = data;
    if (!parent->child) {
        parent->child = opal_std_process_new(CHILD_LATE, NULL, 0, OPAL_ISOLATED_VOID, "ParseError");
        if (parent->mode == SUPERVISED)
            opal_async_supervise(parent->child, offsetof(OpalAsyncVoidResult, error), 1, "start propagate");
        opal_async_start_owned(parent->child, unexpected_disposal);
        return OPAL_ASYNC_YIELD;
    }
    OpalAsyncTask *child = parent->child;
    if (!parent->waiting) {
        if (!atomic_load(&ready)) return OPAL_ASYNC_YIELD;
        if (parent->mode == INHERITED) opal_async_request_stop(opal_current_task);
        else opal_async_request_cancel(child);
        parent->waiting = true;
        opal_async_wait(data, child);
        return OPAL_ASYNC_WAIT;
    }
    assert(!child->notify_worker_stop);
    if (parent->mode == INHERITED) {
        assert(child->cancelled && !child->result && child->suppressed->count == 1);
        assert(!strcmp(child->suppressed->names[0], "invalid digit"));
    } else {
        char *error = parent->mode == SUPERVISED ? opal_async_take_supervised() :
            opal_async_cancel_result(child, offsetof(OpalAsyncVoidResult, error));
        assert(error && !strcmp(error, "invalid digit") && !child->suppressed && !child->result);
        opal_string_release(error);
    }
    opal_async_release(child);
    return parent->mode == INHERITED ? OPAL_ASYNC_CANCELLED : OPAL_ASYNC_DONE;
}

typedef struct { OpalAsyncTask *jobs[OPAL_PROCESS_JOBS + 1]; unsigned joined; bool draining; } Saturated;
static int32_t cancel_before_claim(void *data) {
    Saturated *test = data;
    if (!test->jobs[0]) {
        for (unsigned i = 0; i <= OPAL_PROCESS_JOBS; ++i) {
            test->jobs[i] = opal_std_process_new(CHILD_UNIT, NULL, 0, OPAL_ISOLATED_VOID, NULL);
            opal_async_start_owned(test->jobs[i], unexpected_disposal);
        }
        return OPAL_ASYNC_YIELD;
    }
    if (!test->draining) {
        if (atomic_load(&blocked_launches) != OPAL_PROCESS_WORKERS) return OPAL_ASYNC_YIELD;
        OpalAsyncTask *queued = test->jobs[OPAL_PROCESS_JOBS - 1];
        OpalAsyncTask *waiting = test->jobs[OPAL_PROCESS_JOBS];
        assert(queued->notify_worker_stop && waiting->activated && !waiting->notify_worker_stop);
        opal_async_request_cancel(queued);
        opal_async_request_cancel(waiting);
        /* Prove immediate removal, before the owner grants either this task
         * another poll or the service threads another chance to claim it. */
        OpalIsolatedTaskRequest *request = opal_async_frame(queued);
        assert(opal_isolated_service_poll(request->job, NULL, NULL)->cancelled);
        atomic_store(&hold_launches, false);
        test->draining = true;
    } else {
        OpalAsyncTask *done = test->jobs[test->joined];
        if (test->joined >= OPAL_PROCESS_JOBS - 1) assert(done->cancelled && !done->result);
        else assert(!((OpalAsyncVoidResult *)opal_async_take(done))->error);
        opal_async_release(done);
        if (++test->joined > OPAL_PROCESS_JOBS) return OPAL_ASYNC_DONE;
    }
    opal_async_wait(data, test->jobs[test->joined]);
    return OPAL_ASYNC_WAIT;
}

static int32_t diagnostic_generation(void *data) {
    (void)data;
    OpalIsolatedTaskRequest request = {.diagnostic_generation = opal_terminal_generation};
    const uint8_t note[] = "hello\033";
    const uint8_t malformed[] = {'a', 0, 'b'};
    OpalAsyncQueue *queue = opal_running_queue;
    opal_isolated_task_note(&request, malformed, sizeof(malformed));
    assert(!queue->diagnostics.count);
    opal_isolated_task_note(&request, note, sizeof(note) - 1);
    assert(queue->diagnostics.count == 1 && !strcmp(queue->diagnostics.lines[0], "hello\\x1B\n"));
    assert(opal_terminal_transition(OPAL_TERMINAL_OPENING));
    assert(opal_terminal_transition(OPAL_TERMINAL_FREE));
    opal_diagnostic_sync(queue);
    opal_isolated_task_note(&request, note, sizeof(note) - 1);
    assert(!queue->diagnostics.count);
    return OPAL_ASYNC_DONE;
}

static void stop_before_spawn(void) {
    unsigned before = atomic_load(&launches);
    const uint8_t tag = OPAL_ISOLATED_TEXT;
    char *managed = opal_string_alloc(6);
    assert(managed);
    memcpy(managed, "owned", 6);
    OpalAsyncTask *cold = opal_std_process_new(CHILD_ECHO, &tag, 1, OPAL_ISOLATED_TEXT, NULL);
    opal_std_process_text(cold, 0, managed);
    opal_string_release(managed);
    opal_async_drop_cold(cold);
    OpalAsyncTask *job = opal_std_process_new(CHILD_UNIT, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    expect_error(opal_async_timeout(job, 0, 0, offsetof(OpalAsyncVoidResult, error), 1, unexpected_disposal),
        "TimeoutError", NULL);
    assert(atomic_load(&launches) == before && !opal_runtime_live_heap_bytes());
}

int main(int argc, char **argv) {
    owner_thread = pthread_self();
    if (opal_isolated_child_requested(argc, argv)) return opal_isolated_child_main(dispatch);
    assert(argc == 2);
    stop_before_spawn();
    captures(argv[1]);
    const unsigned before = atomic_load(&launches);
    atomic_store(&hold_launches, true);
    OpalAsyncTask *saturated = opal_async_new(sizeof(Saturated), cancel_before_claim);
    run(saturated);
    opal_async_release(saturated);
    assert(atomic_load(&launches) == before + OPAL_PROCESS_JOBS - 1);
    OpalAsyncTask *diagnostic = opal_async_new(1, diagnostic_generation);
    run(diagnostic);
    opal_async_release(diagnostic);
    OpalAsyncTask *unit = opal_std_process_new(CHILD_UNIT, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    run(unit);
    OpalAsyncVoidResult *result = opal_async_take(unit);
    assert(!result->value && !result->error);
    opal_async_release(unit);
    expect_error(opal_std_process_new(CHILD_MALFORMED, NULL, 0, OPAL_ISOLATED_VOID, NULL), "ProcessTransferError", NULL);
    expect_error(opal_std_process_new(CHILD_ERROR, NULL, 0, OPAL_ISOLATED_VOID, NULL), "ProcessTransferError", NULL);
    expect_error(opal_std_process_new(CHILD_TRAILING, NULL, 0, OPAL_ISOLATED_VOID, NULL), "ProcessCommunicationError", NULL);
    expect_error(opal_std_process_new(CHILD_ABNORMAL, NULL, 0, OPAL_ISOLATED_VOID, "ParseError"),
        "ProcessUnexpectedExitError", "invalid digit");
    atomic_store(&fail_launch, true);
    expect_error(opal_std_process_new(CHILD_UNIT, NULL, 0, OPAL_ISOLATED_VOID, NULL), "ProcessLaunchError", NULL);
    atomic_store(&ready, false);
    deadline_clock = true;
    OpalAsyncTask *timed = opal_std_process_new(CHILD_LATE, NULL, 0, OPAL_ISOLATED_VOID, "ParseError");
    expect_error(opal_async_timeout(timed, 20, 0, offsetof(OpalAsyncVoidResult, error), 1, unexpected_disposal),
        "TimeoutError", "invalid digit");
    deadline_clock = false;
    for (int mode = EXPLICIT; mode <= SUPERVISED; ++mode) {
        atomic_store(&ready, false);
        OpalAsyncTask *root = opal_async_new(sizeof(Parent), stop_job);
        ((Parent *)opal_async_frame(root))->mode = mode;
        run(root);
        assert(!!root->cancelled == (mode == INHERITED));
        opal_async_release(root);
    }
    assert(!opal_runtime_live_heap_bytes());
    return 0;
}
#endif
