/* Exercise the generated ABI against a real scheduler, child and codec. */
#if defined(PROCESS_TASK_PROVIDER)
#include "../runtime/opal_isolated_value.h"
const uint8_t provider_tags[] = {OPAL_ISOLATED_TEXT};
const char provider_text[] = "module é🙂";
const char provider_error[] = "ParseError";
const char provider_family[] = "app.Format";
const char provider_variant[] = "Rejected";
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
static atomic_bool fail_launch, hold_launches, ready, force_grace, stop_sent;
static bool deadline_clock, revoked_diagnostics;
static atomic_bool expire_at_reply_eof, framed_reaped;

pid_t __real_waitpid(pid_t, int *, int);
pid_t __wrap_waitpid(pid_t pid, int *status, int flags) {
    pid_t reaped = __real_waitpid(pid, status, flags);
    if (reaped > 0 && atomic_load(&expire_at_reply_eof)) {
        assert(reaped == pid && WIFSIGNALED(*status) && WTERMSIG(*status) == SIGKILL);
        assert(!atomic_exchange(&framed_reaped, true));
    }
    return reaped;
}

int __real_shutdown(int, int);
int __wrap_shutdown(int fd, int how) {
    int status = __real_shutdown(fd, how);
    if (!status && how == SHUT_WR && atomic_load(&force_grace)) atomic_store(&stop_sent, true);
    return status;
}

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
            *now = (struct timespec){.tv_nsec = atomic_load(&stop_sent) ? OPAL_PROCESS_GRACE_MS * 1000000L : 0};
            return 0;
        }
        if (atomic_load(&force_grace) && atomic_load(&ready) && !revoked_diagnostics) {
            assert(opal_terminal_transition(OPAL_TERMINAL_OPENING));
            revoked_diagnostics = true;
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
    /* Advance grace only after the supervisor has the entire note packet. */
    if (!got && !(flags & MSG_TRUNC) && atomic_load(&expire_at_reply_eof))
        atomic_store(&stop_sent, true);
    if ((flags & MSG_TRUNC) && got == 1 && *(uint8_t *)bytes == 0) atomic_store(&ready, true);
    return got;
}

enum { CHILD_ECHO = 1, CHILD_WORD, CHILD_UNIT, CHILD_ERROR, CHILD_LATE,
       CHILD_MALFORMED, CHILD_TRAILING, CHILD_ABNORMAL, CHILD_STUCK, CHILD_EXACT, CHILD_BARE,
       CHILD_OMITTED, CHILD_UNSOLICITED_NOTES, CHILD_FRAMED_STUCK };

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
    if (entry == CHILD_EXACT || entry == CHILD_BARE) {
        char *error = entry == CHILD_EXACT ? opal_error_source("Rejected", "app.Format") : opal_error_new("BareRejected");
        uint8_t packet[256];
        uint64_t result_size;
        assert(opal_isolated_error_encode(error, NULL, packet, sizeof(packet), &result_size));
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_APPLICATION_ERROR, packet, result_size));
        opal_string_release(error);
        return;
    }
    if (entry == CHILD_STUCK) {
        const uint8_t marker = 0;
        alarm(5);
        assert(opal_isolated_child_diagnostic(child, &marker, 1));
        for (;;) pause();
    }
    if (entry == CHILD_LATE || entry == CHILD_OMITTED || entry == CHILD_FRAMED_STUCK) {
        const uint8_t marker = 0;
        assert(opal_isolated_child_diagnostic(child, &marker, 1));
        struct pollfd stop = {OPAL_ISOLATED_CHILD_DATA, POLLIN, 0};
        assert(poll(&stop, 1, 3000) == 1 && opal_isolated_child_stopping(child));
    }
    if (entry == CHILD_FRAMED_STUCK) {
        uint8_t packet[256];
        uint64_t length;
        char *notes[] = {"CleanupError"};
        alarm(5);
        assert(opal_isolated_stop_notes_encode(notes, 1, 0, packet, sizeof(packet), &length));
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_STOPPED, packet, length));
        assert(!shutdown(OPAL_ISOLATED_CHILD_DATA, SHUT_WR));
        for (;;) pause();
    }
    if (entry == CHILD_OMITTED || entry == CHILD_UNSOLICITED_NOTES) {
        uint8_t packet[OPAL_ISOLATED_STOP_HEADER];
        uint64_t length;
        assert(opal_isolated_stop_notes_encode(NULL, 0, UINT32_MAX, packet, sizeof(packet), &length));
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_STOPPED, packet, length));
        return;
    }
    if (entry == CHILD_ERROR || entry == CHILD_ABNORMAL || entry == CHILD_LATE) {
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
    OpalAsyncTask *exact = opal_std_process_new(CHILD_EXACT, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    opal_std_process_error(exact, "app.Other", "Rejected");
    opal_std_process_error(exact, dlsym(module, "provider_family"), dlsym(module, "provider_variant"));
    assert(!dlclose(module));
    expect_echo(text, "module é🙂");
    assert(!dlopen(image, RTLD_NOW | RTLD_NOLOAD));
    expect_error(error, "invalid digit", NULL);
    run(exact);
    OpalAsyncVoidResult *checked = opal_async_take(exact);
    assert(checked->error && opal_error_is_source(checked->error, "app.Format", "Rejected"));
    opal_string_release((char *)checked->error);
    opal_async_release(exact);

    OpalAsyncTask *wrong_family = opal_std_process_new(CHILD_EXACT, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    opal_std_process_error(wrong_family, "app.Other", "Rejected");
    expect_error(wrong_family, "ProcessTransferError", NULL);
    OpalAsyncTask *bare = opal_std_process_new(CHILD_BARE, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    opal_std_process_error(bare, NULL, "BareRejected");
    expect_error(bare, "BareRejected", NULL);
    unsigned before = atomic_load(&launches);
    OpalAsyncTask *mixed = opal_std_process_new(CHILD_ERROR, NULL, 0, OPAL_ISOLATED_VOID, "ParseError");
    opal_std_process_error(mixed, NULL, "BareRejected");
    expect_error(mixed, "ProcessTransferError", NULL);
    assert(atomic_load(&launches) == before);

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

enum { EXPLICIT, INHERITED, SUPERVISED, FORCED_STOP };
typedef struct { OpalAsyncTask *child; int mode; bool waiting; } Parent;
static int32_t stop_job(void *data) {
    Parent *parent = data;
    if (!parent->child) {
        bool forced = parent->mode == FORCED_STOP;
        parent->child = opal_std_process_new(forced ? CHILD_STUCK : CHILD_LATE, NULL, 0, OPAL_ISOLATED_VOID,
            forced ? NULL : "ParseError");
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
    } else if (parent->mode == FORCED_STOP) {
        assert(child->cancelled && !child->suppressed && !child->result);
        assert(!opal_async_cancel_result(child, offsetof(OpalAsyncVoidResult, error)));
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
        OpalIsolatedTaskRequest *admission = opal_async_frame(waiting);
        assert(queued->notify_worker_stop && waiting->activated && admission->waiting_scope && !admission->job);
        opal_async_request_cancel(queued);
        opal_async_request_cancel(waiting);
        assert(!admission->waiting_scope && !waiting->notify_worker_stop);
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

static void give_admission_turn(OpalAsyncTask *task) {
    assert(!opal_current_task);
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    assert(opal_async_dispatch(task) == OPAL_ASYNC_TIMER);
    opal_current_task = NULL;
}

static void release_reservation(OpalIsolatedServiceJob *reservation) {
    opal_isolated_service_cancel(reservation);
    assert(opal_isolated_service_poll(reservation, NULL, NULL)->cancelled);
    opal_isolated_service_release(reservation);
}

static void wait_in_order(void) {
    OpalIsolatedTaskScope scope;
    opal_isolated_task_enter(&scope);
    int error;
    scope.service = opal_isolated_service_new("/proc/self/exe", 1, OPAL_PROCESS_JOBS,
        OPAL_PROCESS_BYTES, OPAL_PROCESS_GRACE_MS, &error);
    assert(scope.service && !error);
    const size_t max = OPAL_ISOLATED_PACKET_LIMIT;
    const size_t small_reply = (size_t)opal_isolated_error_limit();
    const size_t limits[] = {max, max, max, max - small_reply, small_reply};
    OpalIsolatedServiceJob *reservations[5];
    for (size_t i = 0; i < 5; ++i) {
        uint8_t *input;
        assert(opal_isolated_service_reserve(scope.service, CHILD_UNIT, 0, limits[i],
            &reservations[i], &input) == OPAL_ISOLATED_OK);
    }
    OpalAsyncTask *head = opal_std_process_new(CHILD_ECHO, NULL, 0, OPAL_ISOLATED_TEXT, NULL);
    OpalAsyncTask *middle = opal_std_process_new(CHILD_UNIT, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    OpalAsyncTask *younger = opal_std_process_new(CHILD_UNIT, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    give_admission_turn(head);
    give_admission_turn(middle);
    release_reservation(reservations[4]); /* A small opening cannot bypass the large head. */
    give_admission_turn(younger);
    OpalIsolatedTaskRequest *young = opal_async_frame(younger);
    assert(!young->job);
    opal_async_request_stop(head);
    give_admission_turn(younger);
    assert(!young->job); /* The second waiter is now head, not this retry. */
    opal_async_request_stop(middle);
    give_admission_turn(younger);
    assert(young->job); /* Neither stopped waiter needed another turn to unlink. */
    opal_async_run(younger);
    assert(!((OpalAsyncVoidResult *)opal_async_take(younger))->error);
    opal_async_release(younger);
    opal_async_run(head);
    opal_async_run(middle);
    assert(head->cancelled && middle->cancelled);
    opal_async_release(head);
    opal_async_release(middle);
    for (size_t i = 0; i < 4; ++i) release_reservation(reservations[i]);
    opal_isolated_task_leave(&scope);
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

static void forced_stop_report(void) {
    int pipe_fds[2];
    assert(!pipe(pipe_fds));
    int saved = dup(STDERR_FILENO);
    assert(saved >= 0 && dup2(pipe_fds[1], STDERR_FILENO) == STDERR_FILENO);
    assert(!close(pipe_fds[1]));
    OpalIsolatedTaskScope scope;
    opal_isolated_task_enter(&scope);
    atomic_store(&force_grace, true);
    atomic_store(&ready, false);
    deadline_clock = true;
    OpalAsyncTask *job = opal_std_process_new(CHILD_STUCK, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    opal_std_async_constructed(job, "forced\033site");
    uint64_t first = job->diagnostic_id;
    OpalAsyncTask *timeout = opal_async_timeout(job, 20, 0, offsetof(OpalAsyncVoidResult, error), 1, unexpected_disposal);
    run(timeout);
    OpalAsyncVoidResult *result = opal_async_take(timeout);
    assert(!strcmp(result->error, "TimeoutError") && !error_suppressed_length(result->error));
    opal_string_release((char *)result->error);
    opal_async_release(timeout);
    deadline_clock = false;
    atomic_store(&stop_sent, false);
    atomic_store(&ready, false);
    OpalAsyncTask *root = opal_async_new(sizeof(Parent), stop_job);
    ((Parent *)opal_async_frame(root))->mode = FORCED_STOP;
    run(root);
    assert(!root->cancelled && !root->suppressed && !root->result);
    opal_async_release(root);
    assert(revoked_diagnostics && opal_terminal_transition(OPAL_TERMINAL_FREE));
    atomic_store(&force_grace, false);
    atomic_store(&stop_sent, false);
    opal_isolated_task_leave(&scope);
    assert(!fflush(stderr) && dup2(saved, STDERR_FILENO) == STDERR_FILENO && !close(saved));
    char report[512] = {0}, task[64];
    assert(read(pipe_fds[0], report, sizeof(report) - 1) > 0 && !close(pipe_fds[0]));
    snprintf(task, sizeof(task), "task %" PRIu64, first);
    assert(strstr(report, "outcome unknown") && strstr(report, task) && strstr(report, "forced\\x1Bsite"));
    assert(strstr(report, "1 more"));
}

static void framed_notes_before_forced_reap(void) {
    atomic_store(&ready, false);
    atomic_store(&expire_at_reply_eof, true);
    deadline_clock = true;
    OpalAsyncTask *job = opal_std_process_new(CHILD_FRAMED_STUCK, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    expect_error(opal_async_timeout(job, 20, 0, offsetof(OpalAsyncVoidResult, error), 1, unexpected_disposal),
        "TimeoutError", "CleanupError");
    assert(atomic_load(&stop_sent) && atomic_load(&framed_reaped));
    atomic_store(&stop_sent, false);
    atomic_store(&expire_at_reply_eof, false);
    deadline_clock = false;
}

static void stopped_note_truncation(void) {
    expect_error(opal_std_process_new(CHILD_UNSOLICITED_NOTES, NULL, 0, OPAL_ISOLATED_VOID, NULL),
        "ProcessCommunicationError", NULL);
    atomic_store(&ready, false);
    deadline_clock = true;
    OpalAsyncTask *job = opal_std_process_new(CHILD_OMITTED, NULL, 0, OPAL_ISOLATED_VOID, NULL);
    OpalAsyncTask *timeout = opal_async_timeout(job, 20, 0, offsetof(OpalAsyncVoidResult, error), 1, unexpected_disposal);
    run(timeout);
    OpalAsyncVoidResult *result = opal_async_take(timeout);
    assert(!strcmp(result->error, "TimeoutError") && !error_suppressed_length(result->error));
    assert(opal_error_find_meta(result->error)->truncation.suppressed_count);
    opal_string_release((char *)result->error);
    opal_async_release(timeout);
    deadline_clock = false;

    OpalAsyncSuppressed notes = {.omitted = SIZE_MAX - 1};
    opal_notes_add_omitted(&notes, UINT32_MAX);
    opal_notes_add_omitted(&notes, 1);
    assert(notes.omitted == SIZE_MAX);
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
    forced_stop_report();
    framed_notes_before_forced_reap();
    stopped_note_truncation();
    wait_in_order();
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
