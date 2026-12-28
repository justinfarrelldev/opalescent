/* Drive both real pools through a TaskGroup. Build the uninterruptible
 * call separately so the runtime must pin live code. */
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
#define OPAL_ASYNC_OUTPUT
#include <assert.h>
#include "../runtime/opal_rc.c"
#include "../runtime/opal_string.c"
#include "../runtime/opal_error.c"
#include "../runtime/opal_io.c"
#include "async_scheduler_fixture.h"
#include "../runtime/opal_async_output.c"
#include "async_rc_audit.c"

static const char input_text[] = "owned blocking input";
static const char *provider_path;
static void *provider;
static ProbeCall *provider_entry;
static OpalWorkPool *expected_cpu, *expected_blocking;
static int report_reader;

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

static void cpu_call(void *data) {
    OpalWorkView *view = data;
    check_worker(expected_cpu);
    opal_std_work_return_word(view, opal_std_work_word(view, 0) + 42);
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

enum { BLOCKING_CAPACITY = OPAL_WORK_WIDTH + OPAL_WORK_BACKLOG,
       CLEANUP_REPORT_MS = 10, REPORTS_PER_WORKER = 2 };
typedef struct {
    OpalWorkPacket *packet;
    const char *input;
    uint64_t id, progress;
    unsigned reports;
} LivePacket;
typedef struct {
    OpalAsyncTimer poll;
    OpalAsyncTask *group, *request, *cpu;
    OpalAsyncTask *jobs[BLOCKING_CAPACITY + 1];
    unsigned submitted;
    LivePacket held[OPAL_WORK_WIDTH];
    char line[OPAL_DIAGNOSTIC_BUFFER_CAP + 1];
    size_t line_length;
    enum { START, SUBMIT, FILL_BLOCKING, CPU_WHILE_FULL, CHECK_IMMEDIATE_STOP,
           WAIT_FOR_QUEUED_DRAIN, CPU_DURING_JOIN, WAIT_FOR_REPORTS,
           WAIT_FOR_CLEANUP, SHUTDOWN_DRAINED, GROUP_CLOSED } stage;
} Driver;

static int32_t submit_next(Driver *driver) {
    driver->request = opal_std_group_submit(driver->group, driver->jobs[driver->submitted], unexpected);
    opal_async_wait(driver, driver->request);
    return OPAL_ASYNC_WAIT;
}

static void take_request(Driver *driver) {
    assert(!((OpalAsyncVoidResult *)opal_async_take(driver->request))->error);
    opal_async_release(driver->request);
    driver->request = NULL;
}

static int saturated(const Driver *driver) {
    if (at_gate(&native_gate) != OPAL_WORK_WIDTH || !driver->jobs[BLOCKING_CAPACITY]->activated)
        return 0;
    const OpalWorkRequest *overflow = opal_async_frame(driver->jobs[BLOCKING_CAPACITY]);
    assert(!overflow->submitted && !overflow->reserved && overflow->packet->work.state == OPAL_WORK_NEW);
    const char *capture = overflow->captures[1];
    assert(capture && opal_string_capacity(capture) >= sizeof(input_text) && !strcmp(capture, input_text));
    for (unsigned i = 0; i < BLOCKING_CAPACITY; ++i) {
        const OpalWorkRequest *request = opal_async_frame(driver->jobs[i]);
        if (!request->submitted) return 0;
        /* The overflow job still owns the original submitter string. */
        const char *copy = request->packet->inputs[1].bytes;
        assert(copy && copy != capture && !strcmp(copy, capture));
    }
    return 1;
}

static void check_pool(const Driver *driver, int stopped) {
    OpalWorkPool *pool = &opal_blocking_pool;
    assert(pool->width == OPAL_WORK_WIDTH);
    OpalWorker *lock = &pool->workers[0];
    opal_worker_lock(lock);
    assert(pool->running == OPAL_WORK_WIDTH);
    assert(pool->queued == (stopped ? 0 : OPAL_WORK_BACKLOG));
    for (unsigned i = 0; i < BLOCKING_CAPACITY; ++i) {
        const OpalWorkRequest *request = opal_async_frame(driver->jobs[i]);
        const OpalWork *work = &request->packet->work;
        assert(work->pool == pool && OPAL_WORK_STOP_GET(&work->stop) == stopped);
        assert(work->state == (i < OPAL_WORK_WIDTH ? OPAL_WORK_RUNNING :
                               stopped ? OPAL_WORK_DONE : OPAL_WORK_QUEUED));
    }
    opal_worker_unlock(lock);
}

static int32_t wait_for_cpu(Driver *driver, uint64_t value) {
    driver->cpu = opal_std_work_new(cpu_call, 1, 0, OPAL_WORK_VALUE);
    opal_std_work_capture_word(driver->cpu, 0, value);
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

static void check_pending_shutdown(const Driver *driver) {
    const OpalGroup *group = opal_async_frame(driver->group);
    assert(group->expired && group->alarm && !group->monitoring && group->jobs.sealed);
    assert(driver->request->state == OPAL_WAITING && !driver->request->result);
    assert(!driver->group->result && !driver->group->suppressed);
    assert(opal_work_reserved[1] == OPAL_WORK_WIDTH);
    assert(opal_work_bytes[1] == OPAL_WORK_WIDTH * sizeof(input_text));
    for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
        OpalAsyncTask *job = driver->jobs[i];
        assert(job->owner == driver->group);
        const OpalWorkRequest *request = opal_async_frame(job);
        assert(job->stop_requested && job->notify_worker_stop && !job->result && job->providers);
        assert(!request->joined && request->packet == driver->held[i].packet);
        assert(request->packet->inputs[1].bytes == driver->held[i].input);
        assert(!strcmp(driver->held[i].input, input_text));
        assert(!opal_pool_poll(&request->packet->work, 0));
    }
    assert(provider_loaded());
}

static void format_report(const LivePacket *held, char *line, size_t capacity) {
    int length = snprintf(line, capacity, "shutdown cleanup pending: task #%" PRIu64
                          " resource=blocking worker last progress=turn %" PRIu64 "\n",
                          held->id, held->progress);
    assert(length > 0 && (size_t)length < capacity);
}

static void accept_report(Driver *driver) {
    char expected[sizeof(driver->line)];
    for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
        LivePacket *held = &driver->held[i];
        format_report(held, expected, sizeof(expected));
        if (strcmp(driver->line, expected)) continue;
        assert(held->progress && held->progress < driver->jobs[i]->last_turn);
        ++held->reports;
        return;
    }
    fprintf(stderr, "unexpected TaskGroup diagnostic: %s", driver->line);
    abort();
}

/* Consume actual output-service writes, not a snapshot or a test emitter.
 * Preserve a partial line and bound the reads per scheduler turn. */
static int read_reports(Driver *driver) {
    for (size_t i = 0; i < sizeof(driver->line); ++i) {
        char byte;
        ssize_t n = read(report_reader, &byte, 1);
        if (n < 0 && (errno == EAGAIN || errno == EINTR)) break;
        assert(n == 1 && driver->line_length + 1 < sizeof(driver->line));
        driver->line[driver->line_length++] = byte;
        if (byte == '\n') {
            driver->line[driver->line_length] = '\0';
            accept_report(driver);
            driver->line_length = 0;
        }
    }
    for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i)
        if (driver->held[i].reports < REPORTS_PER_WORKER) return 0;
    return 1;
}

static int32_t drive(void *data) {
    Driver *driver = data;
    const OpalGroup *group = driver->group ? opal_async_frame(driver->group) : NULL;
    switch (driver->stage) {
        case START: {
            driver->group = opal_std_group_open(BLOCKING_CAPACITY + 1);
            char *source = opal_error_duplicate_text(input_text);
            for (unsigned i = 0; i <= BLOCKING_CAPACITY; ++i) {
                OpalAsyncTask *job = opal_std_work_new(i < OPAL_WORK_WIDTH ? provider_entry : unexpected,
                                                      2, 1, OPAL_WORK_CHECKED);
                opal_std_work_capture_word(job, 0, i);
                opal_std_work_capture_text(job, 1, source);
                driver->jobs[i] = job;
            }
            opal_string_release(source);
            driver->stage = SUBMIT;
            return submit_next(driver);
        }
        case SUBMIT:
            take_request(driver);
            if (++driver->submitted <= BLOCKING_CAPACITY) return submit_next(driver);
            driver->stage = FILL_BLOCKING;
            return poll_again(&driver->poll);
        case FILL_BLOCKING:
            if (!saturated(driver)) return poll_again(&driver->poll);
            check_pool(driver, 0);
            assert(opal_work_reserved[1] == BLOCKING_CAPACITY);
            for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
                OpalAsyncTask *job = driver->jobs[i];
                const OpalWorkRequest *request = opal_async_frame(job);
                driver->held[i] = (LivePacket){.packet = request->packet,
                    .input = request->packet->inputs[1].bytes, .id = job->diagnostic_id,
                    .progress = request->submitted_turn};
            }
            assert(!dlclose(provider));
            provider = NULL;
            assert(provider_loaded());
            driver->stage = CPU_WHILE_FULL;
            return wait_for_cpu(driver, 0);
        case CPU_WHILE_FULL:
            take_cpu(driver, 42);
            check_pool(driver, 0);
            /* Zero grace requests an immediate stop. Only the cleanup
             * reporting interval is timed; neither native call has a deadline. */
            driver->request = opal_std_group_shutdown_gracefully(driver->group, 0, CLEANUP_REPORT_MS);
            opal_async_start_owned(driver->request, unexpected);
            driver->stage = CHECK_IMMEDIATE_STOP;
            return OPAL_ASYNC_YIELD;
        case CHECK_IMMEDIATE_STOP:
            assert(group->expired && group->jobs.sealed && driver->request->state == OPAL_WAITING);
            /* FIFO returns here just after shutdown parks, before any
             * stopped worker request gets another poll to remove itself. */
            check_pool(driver, 1);
            driver->stage = WAIT_FOR_QUEUED_DRAIN;
            return poll_again(&driver->poll);
        case WAIT_FOR_QUEUED_DRAIN:
            if (group->jobs.reserved != OPAL_WORK_WIDTH) return poll_again(&driver->poll);
            check_pending_shutdown(driver);
            driver->stage = CPU_DURING_JOIN;
            return wait_for_cpu(driver, 1);
        case CPU_DURING_JOIN:
            take_cpu(driver, 43);
            driver->stage = WAIT_FOR_REPORTS;
            return poll_again(&driver->poll);
        case WAIT_FOR_REPORTS:
            check_pending_shutdown(driver);
            assert(!at_gate(&cleanup_gate));
            if (!read_reports(driver)) return poll_again(&driver->poll);
            release_gate(&native_gate);
            driver->stage = WAIT_FOR_CLEANUP;
            return poll_again(&driver->poll);
        case WAIT_FOR_CLEANUP:
            if (at_gate(&cleanup_gate) != OPAL_WORK_WIDTH) return poll_again(&driver->poll);
            check_pending_shutdown(driver);
            release_gate(&cleanup_gate);
            driver->stage = SHUTDOWN_DRAINED;
            opal_async_wait(driver, driver->request);
            return OPAL_ASYNC_WAIT;
        case SHUTDOWN_DRAINED: {
            take_request(driver);
            assert(!provider_loaded() && !driver->group->first_child && !group->alarm);
            const OpalAsyncSuppressed *notes = driver->group->suppressed;
            assert(notes && notes->count == OPAL_WORK_WIDTH && !notes->omitted);
            for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
                char label[48];
                cleanup_label(label, i);
                assert(!strcmp(notes->names[i], label));
            }
            opal_async_shield_enter();
            opal_std_group_begin_close(driver->group, 0);
            opal_async_wait(driver, driver->group);
            driver->stage = GROUP_CLOSED;
            return OPAL_ASYNC_WAIT;
        }
        case GROUP_CLOSED:
            assert(!opal_std_group_end_close(driver->group));
            opal_async_shield_leave();
            return OPAL_ASYNC_DONE;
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
    int pipe_fd[2], saved_stdout = dup(STDOUT_FILENO);
    assert(saved_stdout >= 0 && !pipe2(pipe_fd, O_NONBLOCK | O_CLOEXEC));
    report_reader = pipe_fd[0];
    assert(dup2(pipe_fd[1], STDOUT_FILENO) == STDOUT_FILENO && !close(pipe_fd[1]));
    OpalAsyncTask *root = opal_async_new(sizeof(Driver), drive);
    opal_async_run_virtual(root);
    assert(!root->cancelled && !root->first_child && !root->child && !root->result);
    assert(root->suppressed && root->suppressed->count == OPAL_WORK_WIDTH);
    assert(dup2(saved_stdout, STDOUT_FILENO) == STDOUT_FILENO);
    assert(!close(saved_stdout) && !close(report_reader));
    const Driver *driver = opal_async_frame(root);
    for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
        const LivePacket *held = &driver->held[i];
        assert(held->reports >= REPORTS_PER_WORKER);
        char line[sizeof(driver->line)];
        format_report(held, line, sizeof(line));
        fputs(line, stdout);
    }
    opal_async_release(root);
    assert(!opal_blocking_pool.width && !opal_cpu_pool.width);
    assert(!opal_work_reserved[0] && !opal_work_reserved[1] && !opal_work_bytes[0] && !opal_work_bytes[1]);
    assert(!opal_runtime_live_heap_bytes());
    puts("blocking workers saturated, cancelled, joined and drained");
    return 0;
}
#endif
