/* A timeout owns one cold job, then waits on it like an ordinary caller.
 * Its alarm is an owner-local registration, not a second application task.
 * The registration may stop the child but never publishes the result. */
#ifndef OPAL_ASYNC_DEADLINE_H
#define OPAL_ASYNC_DEADLINE_H

void opal_async_release(OpalAsyncTask *);
void opal_async_dispose(OpalAsyncTask *);

typedef struct {
    OpalAsyncTask *job, *alarm;
    size_t success_bytes, error_offset;
    int32_t duration, fallible;
    int expired;
    max_align_t packet[];
} OpalDeadline;

static void opal_deadline_drop(void *frame) {
    OpalDeadline *wrapper = frame;
    opal_async_drop_cold(wrapper->job);
    wrapper->job = NULL;
}

/* A timer disarm may synchronously complete the child. Record the decision
 * first and never touch a detached registration after calling stop. */
static void opal_deadline_fire(OpalAsyncTask *owner) {
    OpalDeadline *wrapper = opal_async_frame(owner);
    if (!owner->child || !wrapper->alarm || wrapper->expired) abort();
    wrapper->expired = 1;
    opal_async_request_stop(owner->child);
}

/* A generated safe point is not a scheduler turn. Disarm exactly this
 * alarm, not any unrelated timers that happen to be ready. The running
 * descendant prevents synchronous completion of the whole subtree. */
static void opal_deadline_poll_at(OpalAsyncTask *task, int64_t now) {
    if (now < task->expires_at) return;
    OpalAsyncTask *owner = task->deadline_owner;
    OpalDeadline *wrapper = opal_async_frame(owner);
    if (!wrapper->alarm || wrapper->alarm->state != OPAL_WAITING) abort();
    opal_timer_cancel(opal_running_queue, wrapper->alarm);
    opal_deadline_fire(owner);
}

static void opal_deadline_poll(OpalAsyncTask *task) {
    opal_deadline_poll_at(task, opal_queue_now(opal_running_queue));
}

/* A channel transfer or group admission decides its direct wrapper at
 * commit. An enclosing deadline still covers later work and cleanup. */
static void opal_deadline_commit(OpalAsyncTask *task) {
    if (task->waiter && task->waiter->resume == opal_deadline_step) {
        OpalDeadline *wrapper = opal_async_frame(task->waiter);
        opal_timer_cancel(opal_running_queue, wrapper->alarm);
    }
}

/* Called at publication, not on the later resumption of the wrapper. The
 * clock comparison also covers a result posted before a delayed timer poll. */
static void opal_deadline_decide(OpalAsyncQueue *queue, OpalAsyncTask *owner) {
    OpalDeadline *wrapper = opal_async_frame(owner);
    OpalAsyncTask *alarm = wrapper->alarm;
    OpalAsyncTimer *timer = opal_async_frame(alarm);
    if (timer->deadline_owner != owner) abort();
    timer->deadline_owner = NULL;
    if (alarm->state == OPAL_WAITING) {
        wrapper->expired = opal_queue_now(queue) >= timer->deadline;
        opal_timer_cancel(queue, alarm);
    }
    if (alarm->state != OPAL_COMPLETE) abort();
}

static int32_t opal_deadline_failure(OpalDeadline *wrapper, const char *error) {
    unsigned char *packet = (unsigned char *)wrapper->packet;
    memcpy(packet + wrapper->error_offset, &error, sizeof(error));
    opal_async_publish(wrapper, packet);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_deadline_step(void *frame) {
    OpalDeadline *wrapper = frame;
    OpalAsyncTask *owner = opal_async_owner(frame);
    if (!wrapper->alarm) {
        if (owner->stop_requested || wrapper->duration <= 0) {
            opal_deadline_drop(frame);
            if (owner->stop_requested) return OPAL_ASYNC_CANCELLED;
            return opal_deadline_failure(wrapper, wrapper->duration ? "InvalidDurationError" : "TimeoutError");
        }
        wrapper->alarm = opal_async_sleep_ms(wrapper->duration);
        /* Private alarms bypass scope attachment but cannot outlive the
         * wrapper. Borrow its pinned admission label through disarm. */
        wrapper->alarm->creation_site = owner->creation_site;
        OpalAsyncTimer *timer = opal_async_frame(wrapper->alarm);
        timer->deadline_owner = owner;
        wrapper->alarm->state = OPAL_RUNNING;
        opal_timer_park(opal_running_queue, wrapper->alarm);
        opal_async_wait(frame, wrapper->job);
        /* A successful timeout forwards the child's packet to its caller. */
        wrapper->job->admission = owner->admission;
        /* A tie belongs to the outer deadline, not to a later child.
         * Cache the minimum once at admission for O(1) descendant polls. */
        if (!owner->deadline_owner || timer->deadline < owner->expires_at) {
            wrapper->job->deadline_owner = owner;
            wrapper->job->expires_at = timer->deadline;
        }
        return OPAL_ASYNC_WAIT;
    }

    /* The wait edge is gone and the child's cleanup has finished. Only now
     * may an expiry, inherited stop or application result leave this frame. */
    opal_async_release(wrapper->alarm);
    wrapper->alarm = NULL;
    OpalAsyncTask *job = wrapper->job;
    wrapper->job = NULL;
    if (job->test_failure || owner->stop_requested) {
        opal_async_dispose(job);
        return owner->test_failure ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
    }
    if (wrapper->expired) {
        opal_async_dispose(job);
        char *timeout = "TimeoutError";
#ifdef OPAL_ERROR_MAX_SUPPRESSED
        /* A cancelled child can carry failures even without a packet. */
        timeout = opal_async_finish_error(timeout);
#endif
        return opal_deadline_failure(wrapper, timeout);
    }
    if (job->cancelled) abort();
    /* Move the packet without incrementing its managed fields. For an
     * infallible child the zeroed trailing error field is already success.
     * A fallible child has exactly the wrapper's ABI, including void. */
    size_t bytes = wrapper->fallible ? wrapper->error_offset + sizeof(char *) : wrapper->success_bytes;
    const char *error = NULL;
    if (wrapper->fallible) {
        if (!job->result) abort();
        memcpy(&error, (const unsigned char *)job->result + wrapper->error_offset, sizeof(error));
    }
    /* A zero-sized aggregate still transfers its provider pins. Unlike
     * infallible void, its producer has published an address to take. */
    void *packet = job->result ? opal_async_take_forwarded(job, error != NULL) : NULL;
    if (bytes) {
        if (!packet) abort();
        memcpy(wrapper->packet, packet, bytes);
    }
    opal_async_release(job);
    opal_async_publish(frame, wrapper->packet);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_timeout(OpalAsyncTask *job, int32_t duration, uint64_t success_bytes,
                                  uint64_t error_offset, int32_t fallible, void (*dispose)(void *)) {
    if (!job || job->state != OPAL_COLD || !dispose || job->dispose_result ||
        error_offset > SIZE_MAX - sizeof(OpalDeadline) - sizeof(char *) || success_bytes > error_offset) abort();
    OpalAsyncTask *task = opal_async_new(sizeof(OpalDeadline) + (size_t)error_offset + sizeof(char *), opal_deadline_step);
    OpalDeadline *wrapper = opal_async_frame(task);
    wrapper->duration = duration;
    wrapper->job = job;
    wrapper->error_offset = (size_t)error_offset;
    wrapper->success_bytes = (size_t)success_bytes;
    wrapper->fallible = fallible;
    opal_async_pin_callable(job, (const void *)dispose);
    job->dispose_result = dispose;
    opal_async_set_cold_drop(task, opal_deadline_drop);
    return task;
}
#endif
