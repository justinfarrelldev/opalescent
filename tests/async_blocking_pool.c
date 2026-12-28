/* Drive both real pools through a scheduler-owned scope. Build the
 * uninterruptible call separately so the runtime must pin live code. */
typedef void ProbeCall(void *);
typedef void BindProvider(ProbeCall *, ProbeCall *);

#ifdef BLOCKING_POOL_PROVIDER
static ProbeCall *native_call, *native_cleanup;

void blocking_provider_bind(ProbeCall *call, ProbeCall *cleanup) {
    native_call = call;
    native_cleanup = cleanup;
}

void blocking_provider_entry(void *view) {
    native_call(view);
    native_cleanup(view);
}
#else
#define _GNU_SOURCE
#define OPAL_WORK_DOMAINS
#include <assert.h>
#include "../runtime/opal_rc.c"
#include "../runtime/opal_string.c"
#include "../runtime/opal_error.c"
#include "async_scheduler_fixture.h"
#include "async_rc_audit.c"

static const char input_text[] = "owned blocking input";
static const char *provider_path;
static void *provider;
static ProbeCall *provider_entry;
static OpalWorkPool *expected_cpu, *expected_blocking;
static OpalAsyncWatchdog *watchdog;
static uint64_t watched_owner, watched_child;

typedef struct { unsigned reached; int released; } Gate;
static Gate native_gate, cleanup_gate;
static pthread_mutex_t gate_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t gate_changed = PTHREAD_COND_INITIALIZER;

static void wait_at_gate(Gate *gate) {
    assert(!pthread_mutex_lock(&gate_lock));
    assert(!gate->released && gate->reached < OPAL_WORK_WIDTH);
    ++gate->reached;
    while (!gate->released)
        assert(!pthread_cond_wait(&gate_changed, &gate_lock));
    assert(!pthread_mutex_unlock(&gate_lock));
}

static unsigned at_gate(const Gate *gate) {
    assert(!pthread_mutex_lock(&gate_lock));
    unsigned reached = gate->reached;
    assert(!pthread_mutex_unlock(&gate_lock));
    return reached;
}

static void release_gate(Gate *gate) {
    assert(!pthread_mutex_lock(&gate_lock));
    assert(!gate->released && gate->reached == OPAL_WORK_WIDTH);
    gate->released = 1;
    assert(!pthread_cond_broadcast(&gate_changed));
    assert(!pthread_mutex_unlock(&gate_lock));
}

static void check_worker(const OpalWorkPool *pool) {
    assert(!opal_running_queue && opal_current_task && opal_active_work);
    assert(opal_active_work->pool == pool);
    assert(!opal_active_work->expires_at && !opal_active_work->grace);
}

static void call_native(void *data) {
    OpalWorkView *view = data;
    check_worker(expected_blocking);
    char *text = opal_std_work_text(view, 1);
    assert(text != view->packet->inputs[1].bytes && !strcmp(text, input_text));
    /* This call has no stop protocol. Only the fixture can let it return. */
    wait_at_gate(&native_gate);
    assert(OPAL_WORK_STOP_GET(&opal_active_work->stop));
    assert(!strcmp(text, input_text));
}

static void cleanup_label(char label[48], uint64_t index) {
    snprintf(label, 48, "blocking cleanup %" PRIu64, index);
}

static void cleanup_native(void *data) {
    OpalWorkView *view = data;
    check_worker(expected_blocking);
    assert(OPAL_WORK_STOP_GET(&opal_active_work->stop));
    char label[48];
    cleanup_label(label, opal_std_work_word(view, 0));
    char *error = opal_error_new(label);
    opal_async_suppress_cleanup(error);
    opal_string_release(error);
    wait_at_gate(&cleanup_gate);
    assert(!strcmp(opal_std_work_text(view, 1), input_text));
    assert(opal_current_task->suppressed && opal_current_task->suppressed->count == 1);
}

static void observe_join(void) {
    char snapshot[OPAL_WATCHDOG_BYTES], owner[48], wait[48];
    assert(opal_async_watchdog_read(watchdog, snapshot, sizeof(snapshot)));
    assert(!strstr(snapshot, input_text));
    snprintf(owner, sizeof(owner), "\nTask %" PRIu64 " parent=", watched_owner);
    snprintf(wait, sizeof(wait), " waiting for task %" PRIu64, watched_child);
    char *line = strstr(snapshot, owner);
    assert(line);
    char *end = strchr(line + 1, '\n');
    assert(end);
    *end = '\0';
    const char *blocked = strstr(line, " waiting for task ");
    assert(blocked && !strcmp(blocked, wait));
}

static void cpu_call(void *data) {
    OpalWorkView *view = data;
    check_worker(expected_cpu);
    uint64_t observe = opal_std_work_word(view, 0);
    if (observe) observe_join();
    opal_std_work_return_word(view, observe + 42);
}

static void unexpected(void *data) { (void)data; abort(); }

static int provider_loaded(void) {
    void *loaded = dlopen(provider_path, RTLD_NOW | RTLD_NOLOAD);
    if (!loaded) return 0;
    assert(!dlclose(loaded));
    return 1;
}

static int32_t poll_again(OpalAsyncTimer *poll) {
    poll->armed = 0;
    poll->duration = 1;
    poll->drain_on_stop = 1;
    return OPAL_ASYNC_TIMER;
}

enum { BLOCKING_CAPACITY = OPAL_WORK_WIDTH + OPAL_WORK_BACKLOG };
typedef struct {
    OpalAsyncTimer poll;
    OpalAsyncTask *jobs[BLOCKING_CAPACITY + 1], *joining;
} BlockingScope;

static int32_t blocking_scope_step(void *data) {
    BlockingScope *scope = data;
    if (!scope->jobs[0]) {
        char *source = opal_error_duplicate_text(input_text);
        for (unsigned i = 0; i <= BLOCKING_CAPACITY; ++i) {
            OpalAsyncTask *job = opal_std_work_new(i < OPAL_WORK_WIDTH ? provider_entry : unexpected,
                                                  2, 1, OPAL_WORK_CHECKED);
            opal_std_work_capture_word(job, 0, i);
            opal_std_work_capture_text(job, 1, source);
            scope->jobs[i] = job;
            opal_async_start_owned(job, unexpected);
        }
        opal_string_release(source);
    }
    if (!opal_async_cancel_requested()) return poll_again(&scope->poll);
    if (scope->joining) {
        OpalWorkRequest *drained = opal_async_frame(scope->joining);
        assert(!drained->packet && !scope->joining->notify_worker_stop);
        assert(scope->joining->cancelled && !scope->joining->result);
        opal_async_dispose(scope->joining);
    }
    scope->joining = opal_async_join_next();
    if (!scope->joining) return OPAL_ASYNC_CANCELLED;
    opal_async_wait(data, scope->joining);
    return OPAL_ASYNC_WAIT;
}

static int saturated(const BlockingScope *scope) {
    if (at_gate(&native_gate) != OPAL_WORK_WIDTH || !scope->jobs[BLOCKING_CAPACITY]->activated)
        return 0;
    const OpalWorkRequest *overflow = opal_async_frame(scope->jobs[BLOCKING_CAPACITY]);
    assert(!overflow->submitted && !overflow->reserved && overflow->packet->work.state == OPAL_WORK_NEW);
    for (unsigned i = 0; i < BLOCKING_CAPACITY; ++i) {
        const OpalWorkRequest *request = opal_async_frame(scope->jobs[i]);
        if (!request->submitted) return 0;
    }
    return 1;
}

static void check_pool(const BlockingScope *scope, int stopped) {
    OpalWorkPool *pool = &opal_blocking_pool;
    assert(pool->width == OPAL_WORK_WIDTH);
    OpalWorker *lock = &pool->workers[0];
    opal_worker_lock(lock);
    assert(pool->running == OPAL_WORK_WIDTH);
    assert(pool->queued == (stopped ? 0 : OPAL_WORK_BACKLOG));
    for (unsigned i = 0; i < BLOCKING_CAPACITY; ++i) {
        const OpalWorkRequest *request = opal_async_frame(scope->jobs[i]);
        const OpalWork *work = &request->packet->work;
        assert(work->pool == pool && OPAL_WORK_STOP_GET(&work->stop) == stopped);
        assert(work->state == (i < OPAL_WORK_WIDTH ? OPAL_WORK_RUNNING :
                               stopped ? OPAL_WORK_DONE : OPAL_WORK_QUEUED));
    }
    opal_worker_unlock(lock);
}

typedef struct { OpalWorkPacket *packet; const char *input; } LivePacket;
typedef struct {
    OpalAsyncTimer poll;
    OpalAsyncTask *scope, *cpu;
    LivePacket held[OPAL_WORK_WIDTH];
    enum { START, FILL_BLOCKING, CPU_WHILE_FULL, WAIT_FOR_JOIN, CPU_DURING_JOIN,
           WAIT_FOR_CLEANUP, SCOPE_DRAINED } stage;
} Driver;

static int32_t wait_for_cpu(Driver *driver, uint64_t observe) {
    driver->cpu = opal_std_work_new(cpu_call, 1, 0, OPAL_WORK_VALUE);
    opal_std_work_capture_word(driver->cpu, 0, observe);
    opal_async_wait(driver, driver->cpu);
    return OPAL_ASYNC_WAIT;
}

static void take_cpu(Driver *driver, uint64_t expected) {
    uint64_t word;
    memcpy(&word, opal_async_take(driver->cpu), sizeof(word));
    assert(word == expected && opal_cpu_pool.width);
    opal_async_release(driver->cpu);
    driver->cpu = NULL;
}

static void check_pending_join(Driver *driver, const BlockingScope *scope) {
    assert(driver->scope->state == OPAL_WAITING && driver->scope->child == scope->jobs[0]);
    assert(!driver->scope->result && !driver->scope->suppressed);
    assert(opal_work_reserved[1] == OPAL_WORK_WIDTH);
    assert(opal_work_bytes[1] == OPAL_WORK_WIDTH * sizeof(input_text));
    for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
        OpalAsyncTask *job = scope->jobs[i];
        const OpalWorkRequest *request = opal_async_frame(job);
        assert(job->stop_requested && job->notify_worker_stop && !job->result && job->providers);
        assert(!request->joined && request->packet == driver->held[i].packet);
        assert(request->packet->inputs[1].bytes == driver->held[i].input);
        assert(!strcmp(driver->held[i].input, input_text));
        assert(!opal_pool_poll(&request->packet->work, 0));
    }
    assert(provider_loaded());
}

static int32_t drive(void *data) {
    Driver *driver = data;
    const BlockingScope *scope = driver->scope ? opal_async_frame(driver->scope) : NULL;
    switch (driver->stage) {
        case START:
            driver->scope = opal_async_new(sizeof(BlockingScope), blocking_scope_step);
            opal_async_start(driver->scope);
            driver->stage = FILL_BLOCKING;
            return poll_again(&driver->poll);
        case FILL_BLOCKING:
            if (!saturated(scope)) return poll_again(&driver->poll);
            check_pool(scope, 0);
            assert(opal_work_reserved[1] == BLOCKING_CAPACITY);
            for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
                const OpalWorkRequest *request = opal_async_frame(scope->jobs[i]);
                driver->held[i] = (LivePacket){request->packet, request->packet->inputs[1].bytes};
            }
            assert(!dlclose(provider));
            provider = NULL;
            assert(provider_loaded());
            driver->stage = CPU_WHILE_FULL;
            return wait_for_cpu(driver, 0);
        case CPU_WHILE_FULL:
            take_cpu(driver, 42);
            check_pool(scope, 0);
            opal_async_request_stop(driver->scope);
            /* Cancellation removes all queued packets on this very turn,
             * while neither occupied worker can pick up another call. */
            check_pool(scope, 1);
            driver->stage = WAIT_FOR_JOIN;
            return poll_again(&driver->poll);
        case WAIT_FOR_JOIN:
            if (driver->scope->child != scope->jobs[0] || opal_work_reserved[1] != OPAL_WORK_WIDTH)
                return poll_again(&driver->poll);
            check_pending_join(driver, scope);
            watched_owner = driver->scope->diagnostic_id;
            watched_child = scope->jobs[0]->diagnostic_id;
            driver->stage = CPU_DURING_JOIN;
            return wait_for_cpu(driver, 1);
        case CPU_DURING_JOIN:
            take_cpu(driver, 43);
            check_pending_join(driver, scope);
            assert(!at_gate(&cleanup_gate));
            release_gate(&native_gate);
            driver->stage = WAIT_FOR_CLEANUP;
            return poll_again(&driver->poll);
        case WAIT_FOR_CLEANUP:
            if (at_gate(&cleanup_gate) != OPAL_WORK_WIDTH) return poll_again(&driver->poll);
            check_pending_join(driver, scope);
            release_gate(&cleanup_gate);
            driver->stage = SCOPE_DRAINED;
            opal_async_wait(data, driver->scope);
            return OPAL_ASYNC_WAIT;
        case SCOPE_DRAINED: {
            assert(driver->scope->cancelled && !driver->scope->first_child);
            const OpalAsyncSuppressed *notes = driver->scope->suppressed;
            assert(notes && notes->count == OPAL_WORK_WIDTH && !notes->omitted);
            for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
                char label[48];
                cleanup_label(label, i);
                assert(!strcmp(notes->names[i], label));
            }
            opal_async_release(driver->scope);
            assert(!provider_loaded());
            return OPAL_ASYNC_DONE;
        }
    }
    abort();
}

int main(int argc, char **argv) {
    assert(argc == 2);
    provider_path = argv[1];
    provider = dlopen(provider_path, RTLD_NOW | RTLD_LOCAL);
    assert(provider);
    BindProvider *bind = dlsym(provider, "blocking_provider_bind");
    provider_entry = dlsym(provider, "blocking_provider_entry");
    assert(bind && provider_entry);
    bind(call_native, cleanup_native);
    expected_blocking = &opal_blocking_pool;
    expected_cpu = &opal_cpu_pool;
    watchdog = opal_async_watchdog_new();
    assert(watchdog);
    opal_async_set_watchdog(watchdog);
    OpalAsyncTask *root = opal_async_new(sizeof(Driver), drive);
    opal_async_run(root);
    assert(!root->cancelled && !root->first_child && !root->child && !root->result);
    assert(root->suppressed && root->suppressed->count == OPAL_WORK_WIDTH);
    opal_async_release(root);
    opal_async_set_watchdog(NULL);
    opal_async_watchdog_free(watchdog);
    assert(!opal_blocking_pool.width && !opal_cpu_pool.width);
    assert(!opal_work_reserved[0] && !opal_work_reserved[1] && !opal_work_bytes[0] && !opal_work_bytes[1]);
    assert(!opal_runtime_live_heap_bytes());
    puts("blocking workers saturated, cancelled, joined and drained");
    return 0;
}
#endif
