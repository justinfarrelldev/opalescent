/* Included only in the Linux audit runtime translation unit. The two
 * rendezvous keep scheduling and pool start latency out of the test. */
#include <assert.h>
#include "async_rc_audit.c"

static pthread_mutex_t rendezvous = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t changed = PTHREAD_COND_INITIALIZER;
static enum { BEFORE_WORK, WORK_AT_CHECKPOINT, GRACE_ARMED, THUNK_UNWOUND } phase;
static int64_t armed_deadline;
static OPAL_THREAD_LOCAL OpalGroup *shutdown_group;

int32_t __real_opal_async_helper_poll(void);
int32_t __real_opal_async_take_helper_stop(void);
OpalAsyncTask *__real_opal_std_group_shutdown_gracefully(OpalAsyncTask *, int32_t, int32_t);
int __real_clock_gettime(clockid_t, struct timespec *);

static int32_t shutdown_after_checkpoint(void *frame) {
    assert(!pthread_mutex_lock(&rendezvous));
    int ready = phase == WORK_AT_CHECKPOINT;
    assert(!pthread_mutex_unlock(&rendezvous));
    /* Admission can precede dispatch. Yield instead of blocking the
     * scheduler, so the threaded child can still reach the worker pool. */
    if (!ready) return OPAL_ASYNC_YIELD;
    /* Restore the real resumer before asking the runtime to park and arm. */
    opal_async_owner(frame)->resume = opal_group_request;
    return opal_group_request(frame);
}

OpalAsyncTask *__wrap_opal_std_group_shutdown_gracefully(OpalAsyncTask *owner, int32_t grace, int32_t cleanup) {
    assert(opal_running_queue && !opal_running_queue->virtual_time && !shutdown_group);
    shutdown_group = opal_async_frame(owner);
    assert(!shutdown_group->alarm && grace > 0);
    OpalAsyncTask *request = __real_opal_std_group_shutdown_gracefully(owner, grace, cleanup);
    assert(request->resume == opal_group_request);
    request->resume = shutdown_after_checkpoint;
    return request;
}

int __wrap_clock_gettime(clockid_t clock, struct timespec *sample) {
    if (clock == CLOCK_MONOTONIC && shutdown_group && shutdown_group->alarm) {
        OpalAsyncTimer *timer = opal_async_frame(shutdown_group->alarm);
        if (timer->armed) {
            /* This is the first scheduler clock read after actual timer
             * publication. Hold delivery of scheduler stop until the worker
             * has observed grace through its own detached deadline cell. */
            assert(!pthread_mutex_lock(&rendezvous));
            assert(phase == WORK_AT_CHECKPOINT);
            armed_deadline = timer->deadline;
            phase = GRACE_ARMED;
            assert(!pthread_cond_signal(&changed));
            while (phase != THUNK_UNWOUND)
                assert(!pthread_cond_wait(&changed, &rendezvous));
            shutdown_group = NULL;
            assert(!pthread_mutex_unlock(&rendezvous));
        }
    }
    return __real_clock_gettime(clock, sample);
}

int32_t __wrap_opal_async_helper_poll(void) {
    OpalWork *work = opal_active_work;
    if (!work || opal_rc_debug_counters[OPAL_RC_DEBUG_COUNTER_STRINGS].live_count < 2)
        return __real_opal_async_helper_poll();

    /* The generated computation owns text in addition to the imported
     * argument. Neither an enclosing timeout nor group grace is armed yet. */
    assert(!opal_running_queue && opal_current_task && work->state == OPAL_WORK_RUNNING);
    assert(!work->expires_at && work->grace && !work->grace->outer);
    assert(!OPAL_WORK_DEADLINE_GET(&work->grace->expires_at));
    assert(!__real_opal_async_helper_poll());
    assert(!pthread_mutex_lock(&rendezvous));
    assert(phase == BEFORE_WORK);
    phase = WORK_AT_CHECKPOINT;
    while (phase != GRACE_ARMED)
        assert(!pthread_cond_wait(&changed, &rendezvous));
    int64_t deadline = armed_deadline;
    assert(!pthread_mutex_unlock(&rendezvous));

    assert(OPAL_WORK_DEADLINE_GET(&work->grace->expires_at) == deadline);
    struct timespec when = {deadline / 1000, deadline % 1000 * 1000000};
    int status;
    do status = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &when, NULL);
    while (status == EINTR);
    assert(!status && !OPAL_WORK_STOP_GET(&work->stop));
    int32_t stopped = __real_opal_async_helper_poll();
    assert(stopped);
    return stopped;
}

int32_t __wrap_opal_async_take_helper_stop(void) {
    int32_t stopped = __real_opal_async_take_helper_stop();
    if (opal_active_work) {
        assert(stopped && !OPAL_WORK_STOP_GET(&opal_active_work->stop));
        /* The generated unwind retired the result. The runtime's view
         * still owns the imported argument until the thunk returns. */
        assert(opal_rc_debug_counters[OPAL_RC_DEBUG_COUNTER_STRINGS].live_count == 1);
        assert(!pthread_mutex_lock(&rendezvous));
        assert(phase == GRACE_ARMED);
        phase = THUNK_UNWOUND;
        assert(!pthread_cond_signal(&changed));
        assert(!pthread_mutex_unlock(&rendezvous));
    }
    return stopped;
}

__attribute__((destructor)) static void verify_late_grace(void) {
    assert(phase == THUNK_UNWOUND && !opal_cpu_pool.width);
    fputs("worker observed late group grace before scheduler stop\n", stderr);
}
