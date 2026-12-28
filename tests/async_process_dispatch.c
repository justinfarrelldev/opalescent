#include "../runtime/opal_portability.h"
#include "../runtime/opal_isolated_posix.h"
#include <assert.h>

#if OPAL_ISOLATED_POSIX && !defined(OPAL_CHECKED_IMAGE)
#define OPAL_WORK_DOMAINS
#include "../runtime/opal_error.c"
#include "../runtime/opal_bytes.c"
#include "../runtime/opal_fs.c"
#include "../runtime/opal_isolated_child.c"
#include "../runtime/opal_isolated_value_impl.h"
#define OPAL_PROCESS_DOMAINS
static unsigned scheduler_polls;
static int count_scheduler_poll(struct pollfd *fds, nfds_t count, int timeout) {
    ++scheduler_polls;
    return poll(fds, count, timeout);
}
#define poll count_scheduler_poll
#include "../runtime/opal_async.c"
#undef poll
#endif
#include "../runtime/opal_process_dispatch.h"

#if OPAL_ISOLATED_POSIX && !defined(OPAL_CHECKED_IMAGE) && !defined(OPAL_DISPATCH_TEST_NO_ENTRIES)
static const uint8_t echo_tags[] = {OPAL_ISOLATED_I16, OPAL_ISOLATED_TEXT};

static void echo(OpalWorkView *view) {
    assert(opal_process_active_child && opal_current_task->state == OPAL_RUNNING && !opal_running_queue);
    assert(opal_std_work_word(view, 0) == 0xff80);
    char *value = opal_std_work_text(view, 1);
    assert(!strcmp(value, "é東"));
    void *root = opal_rc_alloc(1, NULL);
    assert(root);
    opal_rc_register_module_root(root);
    opal_string_retain(value);
    opal_std_work_return_text(view, value);
}

static void success(OpalWorkView *view) { opal_std_work_return_word(view, UINT64_MAX); }
static void unit(OpalWorkView *view) { (void)view; }
static void failure(OpalWorkView *view) {
    opal_std_work_return_error(view, "invalid digit 'x' in input");
}

static char *long_string(size_t length) {
    char *value = opal_std_string_alloc_private(length + 1);
    assert(value);
    memset(value, 'x', length);
    value[length] = 0;
    return value;
}
static void oversized_text(OpalWorkView *view) {
    opal_std_work_return_text(view, long_string(OPAL_ISOLATED_PACKET_LIMIT));
}
static void oversized_error(OpalWorkView *view) {
    opal_std_work_return_error(view, long_string(OPAL_ERROR_IDENTITY_BYTES));
}

static int32_t suspend_then_stop(void *frame) {
    unsigned char *phase = frame;
    if (!*phase) {
        *phase = 1;
        return OPAL_ASYNC_YIELD;
    }
    assert(opal_isolated_child_diagnostic(opal_process_active_child, (const uint8_t *)"R", 1));
    struct pollfd stop = {OPAL_ISOLATED_CHILD_DATA, POLLIN, 0};
    assert(poll(&stop, 1, 3000) == 1 && opal_async_loop_stop());
    return OPAL_ASYNC_CANCELLED;
}

typedef struct {
    OpalAsyncTask *blocked, *notifier, *cleanup;
    unsigned cleanup_polls;
    int pipe[2];
    bool on_io;
} ParkedStop;

typedef struct { OpalIoWait wait; int fd; } ParkedIo;

static int32_t park_on_pipe(void *frame) {
    ParkedIo *io = frame;
    if (opal_async_cancel_requested()) return OPAL_ASYNC_CANCELLED;
    int32_t wait = opal_io_wait(&io->wait, io->fd, POLLIN);
    assert(wait == OPAL_ASYNC_IO_WAIT);
    return wait;
}

static int32_t notify_parked(void *frame) {
    ParkedStop *job = *(ParkedStop **)frame;
    assert(job->blocked->state == OPAL_WAITING && job->blocked->registration.generation);
    assert(!opal_running_queue->head);
    assert(job->on_io ? opal_io_pending(opal_running_queue) : opal_running_queue->timer_count == 1);
    assert(opal_isolated_child_diagnostic(opal_process_active_child, (const uint8_t *)"R", 1));
    return OPAL_ASYNC_DONE;
}

static int32_t unwind_parked(void *frame) {
    ParkedStop *job = frame;
    if (!job->blocked && !job->cleanup) {
        if (job->on_io) {
            assert(!pipe(job->pipe));
            job->blocked = opal_async_new(sizeof(ParkedIo), park_on_pipe);
            ((ParkedIo *)opal_async_frame(job->blocked))->fd = job->pipe[0];
        } else job->blocked = opal_async_sleep_ms(60000);
        job->notifier = opal_async_new(sizeof(job), notify_parked);
        *(ParkedStop **)opal_async_frame(job->notifier) = job;
        opal_async_start(job->blocked);
        opal_async_start(job->notifier);
        opal_async_wait(frame, job->blocked);
        return OPAL_ASYNC_WAIT;
    }
    if (!job->cleanup) {
        assert(opal_async_child_cancelled(job->blocked));
        opal_async_release(job->blocked);
        job->blocked = NULL;
        if (job->on_io) {
            assert(!close(job->pipe[0]));
            assert(!close(job->pipe[1]));
        }
        assert(job->notifier->state == OPAL_COMPLETE);
        opal_scope_detach(job->notifier);
        opal_async_release(job->notifier);
        /* The stop socket stays readable. A shielded cleanup must idle on
         * its own timer, without waking repeatedly on the latched stop. */
        opal_async_shield_enter();
        job->cleanup_polls = scheduler_polls;
        job->cleanup = opal_async_sleep_ms(40);
        opal_async_wait(frame, job->cleanup);
        return OPAL_ASYNC_WAIT;
    }
    assert(!opal_async_child_cancelled(job->cleanup) && scheduler_polls == job->cleanup_polls);
    assert(opal_async_take(job->cleanup));
    opal_async_release(job->cleanup);
    opal_async_shield_leave();
    assert(opal_async_loop_stop());
    uint8_t ack[5] = {'A'};
    opal_isolated_write_word(ack + 1, (uint32_t)getpid());
    assert(opal_isolated_child_diagnostic(opal_process_active_child, ack, sizeof(ack)));
    return OPAL_ASYNC_CANCELLED;
}

enum { PARKED_TIMER_STOP = 3, PARKED_IO_STOP };

static void stop_after_dispatch(OpalWorkView *view) {
    uint64_t mode = opal_std_work_word(view, 0);
    if (!mode || mode == PARKED_TIMER_STOP || mode == PARKED_IO_STOP) {
        OpalAsyncTask *root = mode ? opal_async_new(sizeof(ParkedStop), unwind_parked)
            : opal_async_new(1, suspend_then_stop);
        if (mode) ((ParkedStop *)opal_async_frame(root))->on_io = mode == PARKED_IO_STOP;
        opal_async_run(root);
        assert(opal_async_child_cancelled(root));
        opal_async_release(root);
        assert(opal_current_task->stop_requested);
        return;
    }
    assert(opal_isolated_child_diagnostic(opal_process_active_child, (const uint8_t *)"R", 1));
    struct pollfd stop = {OPAL_ISOLATED_CHILD_DATA, POLLIN, 0};
    assert(poll(&stop, 1, 3000) == 1 && opal_isolated_child_stopping(opal_process_active_child));
    if (mode != 2) assert(opal_async_loop_stop());
    if (mode == 1) failure(view);
}

static const OpalProcessEntry echo_entry = {echo, echo_tags, NULL, 2, OPAL_ISOLATED_TEXT};
static const OpalProcessEntry success_entry = {success, NULL, "ParseError", 0, OPAL_ISOLATED_U64};
static const OpalProcessEntry unit_entry = {unit, NULL, NULL, 0, OPAL_ISOLATED_VOID};
static const OpalProcessEntry failure_entry = {failure, NULL, "ParseError", 0, OPAL_ISOLATED_I64};
static const OpalProcessEntry undeclared_entry = {failure, NULL, NULL, 0, OPAL_ISOLATED_I64};
static const OpalProcessEntry oversized_text_entry = {oversized_text, NULL, NULL, 0, OPAL_ISOLATED_TEXT};
static const OpalProcessEntry oversized_error_entry = {oversized_error, NULL, "ParseError", 0, OPAL_ISOLATED_VOID};
static const uint8_t stop_tags[] = {OPAL_ISOLATED_U8};
static const OpalProcessEntry stop_entry = {stop_after_dispatch, stop_tags, "ParseError", 1, OPAL_ISOLATED_VOID};
static const OpalProcessEntry unlisted_entry = {unit, NULL, NULL, 0, OPAL_ISOLATED_VOID};

#define ENTRY(name) \
    __attribute__((used, section("opal_process_entries"))) static const OpalProcessEntry *const name##_slot = &name##_entry
ENTRY(echo);
ENTRY(success);
ENTRY(unit);
ENTRY(failure);
ENTRY(undeclared);
ENTRY(oversized_text);
ENTRY(oversized_error);
ENTRY(stop);

static uint64_t now(void) {
    int64_t milliseconds;
    assert(!opal_monotonic_time_ms(&milliseconds) && milliseconds >= 0);
    return (uint64_t)milliseconds;
}

typedef struct { bool entered; pid_t acknowledged; } StopProbe;

static void ready(void *context, const uint8_t *bytes, size_t size) {
    StopProbe *probe = context;
    if (size == 1 && bytes[0] == 'R') {
        assert(!probe->entered);
        probe->entered = true;
    } else {
        assert(size == 5 && bytes[0] == 'A' && probe->entered && !probe->acknowledged);
        probe->acknowledged = (pid_t)opal_isolated_read_word(bytes + 1);
        assert(probe->acknowledged > 0);
    }
}

static OpalIsolated *run_probe(OpalIsolatedPool *pool, const char *image, uint32_t entry,
    const uint8_t *input, size_t size, size_t limit, bool cancel, StopProbe *probe) {
    OpalIsolated *operation = NULL;
    uint8_t *packet;
    assert(opal_isolated_reserve(pool, entry, size, limit, &operation, &packet) == OPAL_ISOLATED_OK);
    if (size) memcpy(packet, input, size);
    opal_isolated_launch(operation, image);
    bool stopped = false;
    while (!opal_isolated_step(operation, now(), ready, probe)) {
        if (probe->entered && !stopped) {
            assert(cancel);
            opal_isolated_cancel(operation, now());
            stopped = true;
        }
        nanosleep(&(struct timespec){.tv_nsec = 1000000}, NULL);
    }
    assert(stopped == cancel);
    return operation;
}

static OpalIsolated *run(OpalIsolatedPool *pool, const char *image, uint32_t entry,
    const uint8_t *input, size_t size, size_t limit, bool cancel) {
    StopProbe probe = {0};
    OpalIsolated *operation = run_probe(pool, image, entry, input, size, limit, cancel, &probe);
    assert(!probe.acknowledged);
    return operation;
}

static void check_parked_stop(OpalIsolatedPool *pool, const char *image, uint32_t entry, uint8_t mode) {
    const uint8_t request[] = {OPAL_ISOLATED_U8, mode};
    StopProbe probe = {0};
    OpalIsolated *operation = run_probe(pool, image, entry, request, sizeof(request), 1024, true, &probe);
    const OpalIsolatedOutcome *outcome = opal_isolated_outcome(operation);
    if (outcome->status != OPAL_ISOLATED_OK || outcome->terminated)
        fprintf(stderr, "parked stop (%u): status=%d, exit=%d, signal=%d, terminated=%d\n",
            (unsigned)mode, (int)outcome->status, outcome->exit_code, outcome->signal, outcome->terminated);
    assert(outcome->cancelled && !outcome->terminated && outcome->status == OPAL_ISOLATED_OK);
    assert(outcome->kind == OPAL_ISOLATED_NO_PACKET && probe.acknowledged > 0);
    assert(waitpid(probe.acknowledged, NULL, WNOHANG) == -1 && errno == ECHILD);
    opal_isolated_release(operation);
}

static uint32_t listed(const OpalProcessEntry *entry) {
    uint32_t id = opal_std_process_entry(entry);
    assert(id >= 1 && id <= 8);
    return id;
}

static void check_failure(const OpalIsolatedOutcome *outcome) {
    assert(outcome->status == OPAL_ISOLATED_OK && outcome->kind == OPAL_ISOLATED_APPLICATION_ERROR);
    char *error = NULL;
    assert(!opal_isolated_error_decode(outcome->bytes, outcome->size, NULL, 0, "Wrong", &error));
    assert(opal_isolated_error_decode(outcome->bytes, outcome->size, NULL, 0, "ParseError", &error));
    assert(!strcmp(error, "invalid digit 'x' in input"));
    opal_string_release(error);
}

int main(int argc, char **argv) {
    assert(argc == 1 && !opal_std_process_entry(NULL) && !opal_std_process_entry(&unlisted_entry));
    const OpalProcessEntry *unlisted_slot = &echo_entry;
    assert(!opal_std_process_slot(NULL) && !opal_std_process_slot(&unlisted_slot));
    assert(!opal_std_process_slot((const char *)&echo_slot + 1));
    assert(opal_std_process_slot(&echo_slot) == listed(&echo_entry));
    assert(opal_std_process_slot(&failure_slot) == listed(&failure_entry));
    char *image = realpath(argv[0], NULL);
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 2048, 1000);
    assert(image && pool);
    const OpalProcessEntry *entries[] = {&echo_entry, &success_entry, &unit_entry, &failure_entry,
        &undeclared_entry, &oversized_text_entry, &oversized_error_entry, &stop_entry};
    for (size_t i = 0; i < sizeof(entries) / sizeof(*entries); ++i)
        for (size_t j = 0; j < i; ++j) assert(listed(entries[i]) != listed(entries[j]));

    uint8_t input[32];
    uint64_t size;
    const uint64_t words[] = {0xff80, strlen("é東")};
    const char *texts[] = {NULL, "é東"};
    assert(opal_isolated_values_encode(echo_tags, words, texts, 2, input, sizeof(input), &size));
    OpalIsolated *operation = run(pool, image, listed(&echo_entry), input, size, 64, false);
    const OpalIsolatedOutcome *outcome = opal_isolated_outcome(operation);
    assert(outcome->status == OPAL_ISOLATED_OK && outcome->kind == OPAL_ISOLATED_SUCCESS);
    uint64_t bits = 0;
    char *value = NULL;
    assert(opal_isolated_values_decode(outcome->bytes, outcome->size, echo_tags + 1, 1, &bits, &value));
    assert(bits == words[1] && !strcmp(value, texts[1]));
    opal_string_release(value);
    opal_isolated_release(operation);

    operation = run(pool, image, listed(&success_entry), NULL, 0, 9, false);
    outcome = opal_isolated_outcome(operation);
    assert(outcome->status == OPAL_ISOLATED_OK && outcome->kind == OPAL_ISOLATED_SUCCESS);
    value = NULL;
    assert(opal_isolated_values_decode(outcome->bytes, outcome->size, (uint8_t[]){OPAL_ISOLATED_U64}, 1, &bits, &value));
    assert(bits == UINT64_MAX && !value);
    opal_isolated_release(operation);
    operation = run(pool, image, listed(&unit_entry), NULL, 0, 1, false);
    outcome = opal_isolated_outcome(operation);
    assert(outcome->status == OPAL_ISOLATED_OK && outcome->kind == OPAL_ISOLATED_SUCCESS);
    assert(outcome->size == 1 && outcome->bytes[0] == OPAL_ISOLATED_VOID);
    opal_isolated_release(operation);

    operation = run(pool, image, listed(&failure_entry), NULL, 0, 1024, false);
    check_failure(opal_isolated_outcome(operation));
    opal_isolated_release(operation);
    operation = run(pool, image, listed(&undeclared_entry), NULL, 0, 1024, false);
    assert(opal_isolated_outcome(operation)->status == OPAL_ISOLATED_TRANSFER_FAILURE);
    opal_isolated_release(operation);
    operation = run(pool, image, UINT32_MAX, NULL, 0, 16, false);
    assert(opal_isolated_outcome(operation)->status == OPAL_ISOLATED_TRANSFER_FAILURE);
    opal_isolated_release(operation);
    operation = run(pool, image, listed(&echo_entry), input, size, 1, false);
    assert(opal_isolated_outcome(operation)->status == OPAL_ISOLATED_TRANSFER_FAILURE);
    opal_isolated_release(operation);
    input[size] = 0; /* Trailing data after allocating the managed input. */
    operation = run(pool, image, listed(&echo_entry), input, size + 1, 64, false);
    assert(opal_isolated_outcome(operation)->status == OPAL_ISOLATED_TRANSFER_FAILURE);
    opal_isolated_release(operation);

    const OpalProcessEntry *oversize[] = {&oversized_text_entry, &oversized_error_entry};
    for (size_t i = 0; i < sizeof(oversize) / sizeof(*oversize); ++i) {
        operation = run(pool, image, listed(oversize[i]), NULL, 0, 1024, false);
        assert(opal_isolated_outcome(operation)->status == OPAL_ISOLATED_TRANSFER_FAILURE);
        opal_isolated_release(operation);
    }

    for (uint8_t mode = 0; mode <= 2; ++mode) {
        const uint8_t request[] = {OPAL_ISOLATED_U8, mode};
        operation = run(pool, image, listed(&stop_entry), request, sizeof(request), 1024, true);
        outcome = opal_isolated_outcome(operation);
        assert(outcome->cancelled && !outcome->terminated && outcome->unknown_outcome == (mode == 0));
        if (mode == 1) check_failure(outcome);
        else assert(outcome->status == OPAL_ISOLATED_OK && outcome->kind == OPAL_ISOLATED_NO_PACKET);
        opal_isolated_release(operation);
    }
    check_parked_stop(pool, image, listed(&stop_entry), PARKED_TIMER_STOP);
    check_parked_stop(pool, image, listed(&stop_entry), PARKED_IO_STOP);
    opal_isolated_pool_drop(pool);
    free(image);
    assert(!opal_runtime_live_heap_bytes());
    puts("process dispatch: registered entries, owned values, checked replies and stop passed");
    return 0;
}
#else
#if OPAL_ISOLATED_POSIX && defined(OPAL_CHECKED_IMAGE)
static const int inert = 1;
__attribute__((used, section("opal_process_entries"))) static const void *const inert_slot = &inert;
#endif
int main(void) {
#if OPAL_ISOLATED_POSIX && defined(OPAL_CHECKED_IMAGE)
    assert(!opal_std_process_entry(&inert) && !opal_std_process_slot(&inert_slot));
#endif
    int unlisted = 0;
    assert(!opal_std_process_entry(&unlisted) && !opal_std_process_slot(&unlisted));
    puts("process dispatch: ordinary main without entries");
    return 0;
}
#endif
