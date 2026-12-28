/* Drive worker calls through the real cold-drop, timer and observation ABI. */
#define _GNU_SOURCE
#define OPAL_WORK_DOMAINS
#include <assert.h>
#include <stdatomic.h>
#include "../runtime/opal_runtime.h"
#include "../runtime/opal_error.c"
#include "../runtime/opal_portability.h"
static atomic_int clock_ms;
static int worker_clock(int64_t *now) {
    int fake = atomic_load(&clock_ms);
    if (!fake) return opal_monotonic_time_ms(now);
    *now = fake;
    return 0;
}
#define opal_monotonic_time_ms worker_clock
#include "../runtime/opal_async.c"
#undef opal_monotonic_time_ms

static OPAL_THREAD_LOCAL int owner;
static void describe(void *packet) {
    assert(!owner && !opal_running_queue && opal_active_work);
    assert(opal_std_work_word(packet, 0) == 42);
    char *text = opal_std_work_text(packet, 1);
    assert(!strcmp(text, "answer") && opal_runtime_live_heap_bytes());
    /* Return a second share, not a borrow into the imported inputs. */
    opal_std_work_return_text(packet, opal_string_retain(text));
}

static void refuse(void *packet) {
    char *error = opal_error_source("Rejected", "RecordError");
    opal_error_suppress_owned(error, opal_error_new("Cleanup"));
    opal_std_work_return_error(packet, error);
}

static atomic_int entered, unwound;
static void poll_until_stopped(void *packet) {
    (void)packet;
    assert(!opal_async_helper_poll());
    atomic_store(&entered, 1);
    while (!opal_async_helper_poll()) {}
    assert(opal_async_helper_stopped());
    atomic_store(&unwound, 1);
}

static OpalAsyncTask *make_call(void) {
    OpalAsyncTask *task = opal_std_work_new(describe, 2, 0, 0);
    char *source = opal_error_duplicate_text("answer");
    opal_std_work_capture_word(task, 0, 42);
    opal_std_work_capture_text(task, 1, source);
    opal_string_release(source);
    return task;
}

static void echo(void *packet) {
    char *text = opal_std_work_text(packet, 0);
    assert(strlen(text) == OPAL_WORK_CHUNK * 3);
    opal_std_work_return_text(packet, opal_string_retain(text));
}

/* Interrupt each owner-side transfer pass. No partial string may reach
 * the user or the worker, even when the final packet is already joined. */
static void partial(int after_join) {
    OpalAsyncTask *job = opal_std_work_new(echo, 1, 0, 0);
    char *value = opal_string_alloc(OPAL_WORK_CHUNK * 3 + 1);
    memset(value, 'x', OPAL_WORK_CHUNK * 3);
    opal_std_work_capture_text(job, 0, value);
    opal_string_release(value);
    OpalWorkRequest *request = opal_async_frame(job);
    job->state = OPAL_RUNNING;
    opal_current_task = job;
    while (!request->copied || request->joined != after_join) {
        int action = opal_async_dispatch(job);
        assert(action == OPAL_ASYNC_YIELD || action == OPAL_ASYNC_TIMER);
    }
    assert(request->copied == OPAL_WORK_CHUNK && !job->result);
    opal_async_request_stop(job);
    opal_current_task = NULL;
    opal_async_run(job);
    assert(job->cancelled && !job->result && !request->packet);
    opal_async_release(job);
    assert(!opal_runtime_live_heap_bytes());
}

static atomic_int occupied, release_workers, ran;
static void occupy(OpalWork *work) {
    (void)work;
    atomic_fetch_add(&occupied, 1);
    while (!atomic_load(&release_workers)) {}
}
static void count_call(void *packet) {
    (void)packet;
    atomic_fetch_add(&ran, 1);
}

static void cancel_queued(void) {
    OpalWork blockers[OPAL_WORK_WIDTH] = {0};
    for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i) {
        blockers[i].invoke = occupy;
        assert(opal_pool_submit(&opal_blocking_pool, &blockers[i]) == 1);
    }
    while (atomic_load(&occupied) != OPAL_WORK_WIDTH) {}
    OpalAsyncTask *task = opal_std_work_new(count_call, 0, 1, 1);
    task->state = OPAL_RUNNING;
    opal_current_task = task;
    assert(opal_async_dispatch(task) == OPAL_ASYNC_TIMER);
    opal_async_request_stop(task);
    opal_current_task = NULL;
    /* Release the workers before another scheduler turn. A cancelled
     * queued job must already have been removed by the stop callback. */
    OpalWorkRequest *request = opal_async_frame(task);
    assert(opal_pool_poll(&request->packet->work, 0));
    atomic_store(&release_workers, 1);
    for (unsigned i = 0; i < OPAL_WORK_WIDTH; ++i)
        while (!opal_pool_poll(&blockers[i], 0)) {}
    assert(!atomic_load(&ran));
    opal_async_run(task);
    assert(task->cancelled && !task->notify_worker_stop);
    opal_async_release(task);
}

typedef struct { OpalAsyncTask *child; int waiting, inherited, supervised, cleanup, result_kind; } Parent;
static atomic_int running, proceed;
static void late_error(void *packet) {
    atomic_store(&running, 1);
    while (!atomic_load(&proceed)) {}
    refuse(packet);
}
static void cancelled_cleanup(void *packet) {
    (void)packet;
    atomic_store(&running, 1);
    while (!opal_async_helper_poll()) {}
    opal_async_suppress_cleanup("Rejected");
    opal_async_suppress_cleanup("Cleanup");
}
static void unexpected_disposal(void *packet) { (void)packet; abort(); }
static int32_t cancel_running(void *data) {
    Parent *parent = data;
    if (!parent->child) {
        parent->child = opal_std_work_new(parent->cleanup ? cancelled_cleanup : late_error,
                                          0, 1, parent->result_kind);
        if (parent->supervised)
            opal_async_supervise(parent->child, offsetof(OpalAsyncVoidResult, error), 1, "start propagate");
        opal_async_start_owned(parent->child, unexpected_disposal);
        return OPAL_ASYNC_YIELD;
    }
    OpalAsyncTask *child = parent->child;
    if (!parent->waiting) {
        if (!atomic_load(&running)) return OPAL_ASYNC_YIELD;
        if (parent->inherited) opal_async_request_stop(opal_current_task);
        else opal_async_request_cancel(child);
        atomic_store(&proceed, 1);
        parent->waiting = 1;
        opal_async_wait(data, child);
        return OPAL_ASYNC_WAIT;
    }
    assert(!child->notify_worker_stop);
    if (parent->inherited || parent->result_kind != OPAL_WORK_CHECKED) {
        if (!parent->inherited) assert(!opal_async_cancel_result(child, -1));
        assert(child->cancelled && child->suppressed && child->suppressed->count == (parent->cleanup ? 2 : 1));
        if (parent->cleanup) assert(!strcmp(child->suppressed->names[1], "Cleanup"));
        assert(!strcmp(child->suppressed->names[0], "Rejected"));
    } else {
        char *error = parent->supervised ? opal_async_take_supervised() :
            opal_async_cancel_result(child, offsetof(OpalAsyncVoidResult, error));
        assert(error && !strcmp(error, "Rejected") && error_suppressed_length(error) == 1);
        assert(!child->suppressed && !child->result);
        opal_string_release(error);
    }
    opal_async_release(child);
    return parent->inherited ? OPAL_ASYNC_CANCELLED : OPAL_ASYNC_DONE;
}

static void stop_failure(int inherited, int supervised, int cleanup, int result_kind) {
    atomic_store(&running, 0);
    atomic_store(&proceed, 0);
    OpalAsyncTask *owner_task = opal_async_new(sizeof(Parent), cancel_running);
    Parent *parent = opal_async_frame(owner_task);
    parent->inherited = inherited;
    parent->supervised = supervised;
    parent->cleanup = cleanup;
    parent->result_kind = result_kind;
    opal_async_run(owner_task);
    assert(!!owner_task->suppressed == (inherited || result_kind != OPAL_WORK_CHECKED));
    opal_async_release(owner_task);
    assert(!opal_runtime_live_heap_bytes());
}

static atomic_int checked_deadline;
static void expire_inside_worker(void *packet) {
    (void)packet;
    assert(!opal_async_helper_poll());
    atomic_store(&clock_ms, 1009);
    assert(!opal_async_helper_poll());
    atomic_store(&clock_ms, 1010);
    assert(opal_async_helper_poll() && opal_async_helper_stopped());
    atomic_store(&checked_deadline, 1);
}

/* Hold the scheduler after dispatching the job but before it can fire
 * the alarm. The worker may unwind locally; only the wrapper can decide. */
static void worker_deadline(void) {
    atomic_store(&clock_ms, 1000);
    OpalAsyncTask *job = opal_std_work_new(expire_inside_worker, 0, 0, 1);
    OpalAsyncTask *root = opal_async_timeout(job, 10, 0, sizeof(void *), 0, unexpected_disposal);
    OpalDeadline *deadline = opal_async_frame(root);
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    opal_current_task = root;
    root->state = OPAL_RUNNING;
    assert(opal_async_dispatch(root) == OPAL_ASYNC_WAIT);
    root->state = OPAL_WAITING;
    opal_async_schedule(&queue, job);
    assert(opal_async_take_ready(&queue) == job);
    opal_current_task = job;
    job->state = OPAL_RUNNING;
    assert(opal_async_dispatch(job) == OPAL_ASYNC_TIMER);
    while (!atomic_load(&checked_deadline)) {}
    assert(!deadline->expired && !job->stop_requested);
    OpalWorkRequest *request = opal_async_frame(job);
    while (!opal_pool_poll(&request->packet->work, 0)) {}
    opal_async_schedule(&queue, job);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    opal_async_drain(&queue);
    opal_pool_close(&opal_cpu_pool);
    assert(deadline->expired && root->state == OPAL_COMPLETE);
    OpalAsyncVoidResult *outcome = opal_async_take(root);
    assert(!strcmp(outcome->error, "TimeoutError"));
    opal_string_release((char *)outcome->error);
    opal_async_release(root);
    atomic_store(&clock_ms, 0);
}

enum GraceCase { GRACE_DIRECT, GRACE_ARMED, GRACE_NESTED, GRACE_INNER, GRACE_SHIELDED, GRACE_VIRTUAL };
static atomic_int grace_checkpoint, grace_observed;

static void grace_barrier(int checkpoint) {
    atomic_store(&grace_observed, checkpoint);
    while (atomic_load(&grace_checkpoint) <= checkpoint) {}
}

static void check_grace(void *packet) {
    uint64_t which = opal_std_work_word(packet, 0);
    assert(!opal_current_task->owner && !opal_running_queue);
    assert(!opal_async_helper_poll());
    grace_barrier(1);
    assert(!opal_async_helper_poll());
    grace_barrier(2);
    if (which == GRACE_SHIELDED || which == GRACE_VIRTUAL) {
        assert(!opal_async_helper_poll());
        grace_barrier(3);
    }
    /* A worker's own synchronous cleanup also masks an expired grace. */
    opal_async_shield_enter();
    assert(!opal_async_helper_poll());
    opal_async_shield_leave();
    assert(opal_async_helper_poll() && opal_async_helper_stopped());
}

typedef struct {
    OpalAsyncTask *group, *job, *wait, *inner;
    enum GraceCase which;
    int phase;
} GraceRoot;
typedef struct { GraceRoot *root; OpalAsyncTask *wait; int phase; } GraceInner;
typedef struct { GraceRoot *root; int waiting; } GraceAdmission;

static void take_group_ok(OpalAsyncTask *wait) {
    assert(!((OpalAsyncVoidResult *)opal_async_take(wait))->error);
    opal_async_release(wait);
}

static int32_t grace_inner(void *data) {
    GraceInner *state = data;
    GraceRoot *root = state->root;
    if (!state->phase) {
        root->inner = opal_std_group_open(1);
        state->wait = opal_std_group_submit(root->inner, root->job, unexpected_disposal);
    } else if (state->phase == 1) {
        take_group_ok(state->wait);
        state->wait = root->which == GRACE_NESTED ? opal_std_group_monitor(root->inner, 1) :
            opal_std_group_shutdown_gracefully(root->inner, root->which == GRACE_INNER ? 10 : 20, 20);
    } else if (state->phase == 2) {
        if (state->wait->cancelled) opal_async_dispose(state->wait);
        else take_group_ok(state->wait);
        opal_async_shield_enter();
        opal_std_group_begin_close(root->inner, 0);
        state->wait = root->inner;
    } else {
        assert(!opal_std_group_end_close(root->inner));
        opal_async_shield_leave();
        return opal_async_loop_stop() ? OPAL_ASYNC_CANCELLED : OPAL_ASYNC_DONE;
    }
    ++state->phase;
    opal_async_wait(data, state->wait);
    return OPAL_ASYNC_WAIT;
}

static int32_t grace_shield(void *data) {
    OpalAsyncTask *child = *(OpalAsyncTask **)data;
    if (!opal_current_task->shield_depth) {
        opal_async_shield_enter();
        opal_async_wait(data, child);
        return OPAL_ASYNC_WAIT;
    }
    assert(!child->cancelled && !child->result);
    opal_async_release(child);
    opal_async_shield_leave();
    assert(opal_async_loop_stop());
    return OPAL_ASYNC_CANCELLED;
}

static int32_t grace_admission(void *data) {
    GraceAdmission *state = data;
    GraceRoot *root = state->root;
    if (state->waiting) {
        assert(root->job->cancelled && !root->job->result);
        opal_async_release(root->job);
        return OPAL_ASYNC_CANCELLED;
    }
    if (!((OpalGroup *)opal_async_frame(root->group))->alarm) return OPAL_ASYNC_YIELD;
    state->waiting = 1;
    opal_async_wait(data, root->job);
    return OPAL_ASYNC_WAIT;
}

static int32_t grace_work_step(void *data) {
    int32_t action = opal_work_step(data);
    assert(action != OPAL_ASYNC_DONE); /* Only the owner's stop may retire this packet. */
    return action;
}

static OpalAsyncTask *grace_member(GraceRoot *root) {
    root->job = opal_std_work_new(check_grace, 1, 0, OPAL_WORK_VOID);
    root->job->resume = grace_work_step;
    opal_std_work_capture_word(root->job, 0, root->which);
    if (root->which == GRACE_DIRECT || root->which == GRACE_VIRTUAL) return root->job;
    if (root->which == GRACE_ARMED) {
        OpalAsyncTask *member = opal_async_new(sizeof(GraceAdmission), grace_admission);
        ((GraceAdmission *)opal_async_frame(member))->root = root;
        return member;
    }
    OpalAsyncTask *inner = opal_async_new(sizeof(GraceInner), grace_inner);
    ((GraceInner *)opal_async_frame(inner))->root = root;
    if (root->which != GRACE_SHIELDED) return inner;
    OpalAsyncTask *shield = opal_async_new(sizeof(OpalAsyncTask *), grace_shield);
    *(OpalAsyncTask **)opal_async_frame(shield) = inner;
    return shield;
}

static void grace_release_at(int checkpoint, int time) {
    while (atomic_load(&grace_observed) < checkpoint - 1) {}
    atomic_store(&clock_ms, time);
    atomic_store(&grace_checkpoint, checkpoint);
}

static void grace_hold_owner(GraceRoot *root) {
    OpalGroup *outer = opal_async_frame(root->group);
    assert(outer->alarm && !outer->expired);
    /* Advance to the deadline while this turn owns every scheduler callback. */
    grace_release_at(2, 1009);
    grace_release_at(3, 1010);
    if (root->which == GRACE_VIRTUAL || root->which == GRACE_SHIELDED) {
        while (atomic_load(&grace_observed) < 3) {}
        if (root->which == GRACE_VIRTUAL) opal_running_queue->virtual_ms = 10;
        while (!outer->expired) {
            assert(outer->alarm);
            opal_timer_poll(opal_running_queue);
        }
        assert(root->job->stop_requested == (root->which == GRACE_VIRTUAL));
        grace_release_at(4, 1020);
    }
    OpalWorkRequest *request = opal_async_frame(root->job);
    while (!opal_pool_poll(&request->packet->work, 0)) {}
    if (root->which != GRACE_SHIELDED && root->which != GRACE_VIRTUAL)
        assert(!outer->expired && !outer->jobs.sealed && !root->job->stop_requested);
    if (root->which == GRACE_INNER || root->which == GRACE_SHIELDED)
        assert(!((OpalGroup *)opal_async_frame(root->inner))->expired && !root->job->stop_requested);
}

static int32_t grace_root(void *data) {
    GraceRoot *root = data;
    if (!root->phase) {
        root->group = opal_std_group_open(1);
        root->wait = opal_std_group_submit(root->group, grace_member(root), unexpected_disposal);
    } else if (root->phase == 1) {
        if ((root->which != GRACE_ARMED && atomic_load(&grace_observed) < 1) ||
            (root->inner && !((OpalGroup *)opal_async_frame(root->inner))->alarm)) return OPAL_ASYNC_YIELD;
        take_group_ok(root->wait);
        root->wait = opal_std_group_shutdown_gracefully(root->group, root->which == GRACE_INNER ? 20 : 10, 20);
        opal_async_start(root->wait);
        ++root->phase;
        return OPAL_ASYNC_YIELD;
    } else if (root->phase == 2) {
        if (root->wait->state != OPAL_WAITING || atomic_load(&grace_observed) < 1) return OPAL_ASYNC_YIELD;
        grace_hold_owner(root);
    } else {
        take_group_ok(root->wait);
        if (root->phase == 4) return OPAL_ASYNC_DONE;
        assert(((OpalGroup *)opal_async_frame(root->group))->expired == (root->which != GRACE_INNER));
        root->wait = opal_std_group_close(root->group, 0);
    }
    ++root->phase;
    opal_async_wait(data, root->wait);
    return OPAL_ASYNC_WAIT;
}

static void later_group_grace(enum GraceCase which) {
    atomic_store(&clock_ms, 1000);
    atomic_store(&grace_checkpoint, 0);
    atomic_store(&grace_observed, 0);
    OpalAsyncTask *root = opal_async_new(sizeof(GraceRoot), grace_root);
    ((GraceRoot *)opal_async_frame(root))->which = which;
    if (which == GRACE_VIRTUAL) opal_async_run_virtual(root);
    else opal_async_run(root);
    opal_async_release(root);
    atomic_store(&clock_ms, 0);
    assert(!opal_runtime_live_heap_bytes());
}

static void byte_pressure(void) {
    /* Reserve almost the entire input budget without allocating a large
     * buffer. Admission must not acquire the first half of a two-input call
     * while waiting for the second half. */
    opal_work_bytes[0] = OPAL_WORK_INPUT_LIMIT - 6;
    OpalAsyncTask *job = opal_std_work_new(count_call, 2, 0, 1);
    opal_std_work_capture_text(job, 0, "abc");
    opal_std_work_capture_text(job, 1, "de");
    job->state = OPAL_RUNNING;
    opal_current_task = job;
    OpalWorkRequest *request = opal_async_frame(job);
    while (opal_async_dispatch(job) == OPAL_ASYNC_YIELD) {}
    assert(!request->submitted && !request->packet->inputs[0].bytes);
    assert(opal_work_bytes[0] == OPAL_WORK_INPUT_LIMIT - 6);
    --opal_work_bytes[0];
    assert(opal_async_dispatch(job) == OPAL_ASYNC_YIELD);
    assert(request->packet->inputs[0].bytes && opal_work_bytes[0] == OPAL_WORK_INPUT_LIMIT);
    opal_async_request_stop(job);
    assert(opal_async_dispatch(job) == OPAL_ASYNC_CANCELLED);
    assert(opal_work_bytes[0] == OPAL_WORK_INPUT_LIMIT - 7 && !opal_work_reserved[0]);
    opal_work_bytes[0] = 0;
    opal_current_task = NULL;
    job->state = OPAL_COMPLETE;
    opal_async_release(job);
    assert(!atomic_load(&ran));
}

/* Probe impossible requests without allocating the production-sized
 * buffers. The checked arithmetic must fail before the allocator runs. */
static void impossible_input(void) {
    OpalAsyncTask *task = opal_std_work_new(count_call, 1, 0, 1);
    opal_std_work_capture_text(task, 0, "x");
    OpalWorkRequest *request = opal_async_frame(task);
    request->input_bytes = OPAL_WORK_INPUT_LIMIT - 1;
    opal_work_measure(request);
    abort();
}

static const uint8_t *expected_backing;
static void scan_bytes(void *raw) {
    OpalBytes *bytes = opal_std_work_bytes(raw, 0);
    assert(bytes->length == 3 && !memcmp(bytes->data, "a\0b", 3));
    if (expected_backing) assert(bytes->data == expected_backing);
    opal_rc_inc(bytes);
    opal_std_work_return_bytes(raw, bytes);
}
static int32_t share_polls;
static int32_t stop_share(void) { return ++share_polls == 2; }
static void byte_views(void) {
    OpalBytes *large = opal_work_bytes_new(32768);
    memset(large->data, 0, large->length);
    assert(!opal_std_share_bytes_chunked(large, stop_share));
    assert(share_polls == 2 && !opal_shared_charge());
    opal_rc_dec(large);
    for (int shared = 0; shared <= 1; ++shared) {
        OpalBytes *plain = opal_work_bytes_new(3);
        memcpy(plain->data, "a\0b", 3);
        OpalBytes *input = plain;
        if (shared) {
            input = opal_std_share_bytes(plain);
            assert(input != plain && input->data != plain->data);
            expected_backing = input->data;
            opal_rc_dec(plain);
        }
        OpalAsyncTask *jobs[8];
        for (int i = 0; i < 8; ++i) {
            jobs[i] = opal_std_work_new(scan_bytes, 1, 0, OPAL_WORK_VALUE);
            opal_std_work_capture_bytes(jobs[i], 0, input);
        }
        opal_rc_dec(input);
        for (int i = 0; i < 8; ++i) {
            if (!i) { opal_async_drop_cold(jobs[i]); continue; }
            opal_async_run(jobs[i]);
            OpalBytes *result = *(OpalBytes **)opal_async_take(jobs[i]);
            opal_async_release(jobs[i]);
            assert(result->length == 3 && !memcmp(result->data, "a\0b", 3));
            if (shared) assert(result->data == expected_backing && opal_shared_charge() == 3);
            opal_rc_dec(result);
        }
        expected_backing = NULL;
        assert(!opal_shared_charge() && !opal_runtime_live_heap_bytes());
    }
}

static size_t labels, retired;
static void return_index(void *packet) {
    opal_std_work_return_word(packet, opal_std_work_word(packet, 0));
}
static OpalAsyncTask *indexed(void *source, void *unused, uint64_t index) {
    assert(source == &labels && !unused && index == labels++);
    OpalMap *map = opal_async_frame(opal_current_task);
    assert(map->result.items->capacity <= 6 && index < opal_array_len(map->values) + 6);
    OpalAsyncTask *job = opal_std_work_new(return_index, 1, 0, OPAL_WORK_VALUE);
    opal_std_work_capture_word(job, 0, index);
    return job;
}
static void retire_source(void *source, void *unused) {
    assert(source == &labels && !unused);
    ++retired;
}
static void dispose_index(void *packet) { assert(packet); }
static int32_t stop_window(void *data) {
    OpalAsyncTask **child = data;
    if (!*child) {
        *child = opal_async_map_concurrent(&labels, 100, 6, NULL, indexed,
                                           retire_source, dispose_index, 0, 0);
        opal_std_map_values(*child, sizeof(uint64_t), _Alignof(uint64_t), NULL);
        opal_async_start(*child);
    }
    if (labels <= 6) return OPAL_ASYNC_YIELD;
    if ((*child)->state != OPAL_COMPLETE) {
        OpalMap *map = opal_async_frame(*child);
        assert(opal_array_len(map->values) && map->result.items->count);
        opal_async_request_stop(*child);
        opal_async_wait(data, *child);
        return OPAL_ASYNC_WAIT;
    }
    assert((*child)->cancelled && !(*child)->result && retired == 1 && labels < 100);
    opal_async_release(*child);
    return OPAL_ASYNC_DONE;
}
static void ordered_workers(void) {
    for (size_t count = 0; count <= 100; count += 100) {
        labels = retired = 0;
        OpalAsyncTask *job = opal_async_map_concurrent(&labels, count, 6, NULL, indexed,
                                                       retire_source, unexpected_disposal, 0, 0);
        opal_std_map_values(job, sizeof(uint64_t), _Alignof(uint64_t), NULL);
        assert(!labels && !retired);
        opal_async_run(job);
        void *array = *(void **)opal_async_take(job);
        opal_async_release(job);
        assert(labels == count && retired == 1 && opal_array_len(array) == count);
        uint64_t *values = opal_array_data(array, _Alignof(uint64_t));
        for (size_t i = 0; i < count; ++i) assert(values[i] == i);
        opal_rc_dec(array);
    }
    labels = retired = 0;
    OpalAsyncTask *parent = opal_async_new(sizeof(OpalAsyncTask *), stop_window);
    opal_async_run(parent);
    opal_async_release(parent);
    assert(!opal_runtime_live_heap_bytes());
}

int main(int argc, char **argv) {
    byte_views();
    ordered_workers();
    owner = 1;
    if (argc == 2 && !strcmp(argv[1], "oversize")) impossible_input();
    byte_pressure();
    worker_deadline();
    for (enum GraceCase which = GRACE_DIRECT; which <= GRACE_VIRTUAL; ++which) later_group_grace(which);
    cancel_queued();
    OpalAsyncTask *unit = opal_std_work_new(count_call, 0, 0, 1);
    opal_async_run(unit);
    assert(!unit->result && !unit->cancelled && atomic_load(&ran) == 1);
    opal_async_release(unit);
    OpalAsyncTask *checked = opal_std_work_new(count_call, 0, 0, OPAL_WORK_CHECKED);
    opal_async_run(checked);
    OpalAsyncVoidResult *success = opal_async_take(checked);
    assert(!success->error && atomic_load(&ran) == 2);
    opal_async_release(checked);
    stop_failure(0, 0, 1, OPAL_WORK_VOID);
    stop_failure(0, 0, 1, OPAL_WORK_VALUE);
    for (int cleanup = 0; cleanup <= 1; ++cleanup) {
        stop_failure(0, 0, cleanup, OPAL_WORK_CHECKED);
        stop_failure(0, 1, cleanup, OPAL_WORK_CHECKED);
        stop_failure(1, 0, cleanup, OPAL_WORK_CHECKED);
    }
    partial(0);
    partial(1);
    opal_async_drop_cold(make_call());
    assert(!opal_runtime_live_heap_bytes() && !opal_cpu_pool.width);
    OpalAsyncTask *task = make_call();
    opal_async_run(task);
    char **out = opal_async_take(task);
    assert(!strcmp(*out, "answer"));
    opal_string_release(*out);
    opal_async_release(task);
    assert(!opal_cpu_pool.width && !opal_runtime_live_heap_bytes());

    task = opal_std_work_new(refuse, 0, 1, OPAL_WORK_CHECKED);
    opal_async_run_virtual(task);
    OpalAsyncVoidResult *result = opal_async_take(task);
    assert(opal_error_is_source(result->error, "RecordError", "Rejected"));
    assert(error_suppressed_length(result->error) == 1);
    opal_string_release((char *)result->error);
    opal_async_release(task);
    assert(!opal_blocking_pool.width && !opal_runtime_live_heap_bytes());

    task = opal_std_work_new(poll_until_stopped, 0, 0, 1);
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    assert(opal_async_dispatch(task) == OPAL_ASYNC_TIMER);
    while (!atomic_load(&entered)) {}
    opal_async_request_stop(task);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    opal_async_run(task);
    assert(task->cancelled && !task->result && !opal_cpu_pool.width && atomic_load(&unwound));
    opal_async_release(task);
    assert(!opal_runtime_live_heap_bytes());
    return 0;
}
