/* A pull and the callback it constructs share one permit. Completed tasks
 * stay charged until observed, so neither input nor output grows with the
 * number of items processed. All transitions are local to the executor. */
#ifndef OPAL_ASYNC_EACH_H
#define OPAL_ASYNC_EACH_H

typedef OpalAsyncTask *(*OpalEachFactory)(void *, void *);
typedef struct {
    OpalAsyncVoidResult result;
    OpalChannelEndpoint *receiver;
    void *callback;
    OpalEachFactory make;
    void (*drop)(void *), (*dispose)(void *);
    OpalAsyncTask *pull, *first, *last, *primary;
    uint64_t primary_admission;
    int32_t limit, reserved, checked;
    int ended, sealed;
} OpalEach;

static void opal_each_drop(void *data) {
    OpalEach *each = data;
    if (!each->receiver || each->reserved || each->first || each->pull) abort();
    opal_std_channel_release(each->receiver);
    each->receiver = NULL;
    each->drop(each->callback);
    each->callback = NULL;
}

/* The membership list contains only unfinished children. Close the input
 * before draining them. A nested disarm can complete a sibling immediately. */
static void opal_each_seal(OpalEach *each) {
    if (each->sealed) return;
    each->sealed = 1;
    OpalAsyncTask *owner = opal_async_owner(each);
    for (OpalAsyncTask *job = owner->first_child, *next; job; job = next) {
        next = job->next_sibling;
        opal_async_request_stop(job);
    }
    if (each->receiver) opal_std_channel_close(each->receiver);
    else opal_group_wake_all(each);
}

/* Use the now-idle ready link for one bounded completion queue. A parked
 * pull is an ordinary sibling, not the owner's exclusive wait edge. */
static void opal_each_completed(OpalAsyncQueue *queue, OpalAsyncTask *job) {
    OpalAsyncTask *owner = job->owner;
    OpalEach *each = opal_async_frame(owner);
    if (!each->reserved || job->waiter || job->next) abort();
    opal_scope_detach(job);
    if (each->last) each->last->next = job;
    else each->first = job;
    each->last = job;
    OpalAsyncVoidResult *out = job->result;
    int failed = out && (out->error || (job == each->pull && out->value &&
        ((OpalChannelPacket *)out->value)->pull_error));
    if (!each->sealed && (failed || job->test_failure)) {
        each->primary = job;
        each->primary_admission = job->admission;
        opal_each_seal(each);
    }
    if (owner->resume == opal_group_step) opal_group_notify(owner);
    else if (owner->state == OPAL_WAITING) opal_async_schedule(queue, owner);
    else if (owner->state != OPAL_READY && owner->state != OPAL_RUNNING) abort();
}

/* Drop the borrowed item only after the cold factory has captured its own
 * shares. Literal pins must also follow the job, not the long-lived owner. */
static int opal_each_dispatch(OpalEach *each, OpalChannelPacket *packet) {
    OpalAsyncTask *job = each->make(each->callback, packet->payload);
    if (!job) {
        if (!opal_current_task->test_failure) abort();
        opal_std_channel_dispose(packet);
        opal_each_seal(each);
        return 0;
    }
    opal_channel_adopt(job, packet);
    opal_std_channel_dispose(packet);
    opal_async_start_owned(job, each->dispose);
    return 1;
}

static void opal_each_observe(OpalEach *each, OpalAsyncTask *job) {
    if (!each->reserved) abort();
    int primary = job == each->primary;
    if (primary) each->primary = NULL;
    if (job == each->pull) {
        each->pull = NULL;
        OpalAsyncVoidResult *out = job->result ? opal_async_take(job) : NULL;
        OpalChannelPacket *packet = out ? out->value : NULL;
        if (out && out->error) abort();
        if (!packet) each->ended = 1;
        else if (packet->pull_error) {
            if (primary) opal_channel_unpack(packet, &each->result.error, sizeof(each->result.error));
            else {
                const char *error;
                if (packet->size != sizeof(error)) abort();
                memcpy(&error, packet->payload, sizeof(error));
                uint64_t enclosing = opal_reporting_enter(job);
                opal_async_suppress(error);
                opal_reporting_leave(enclosing);
                opal_std_channel_dispose(packet);
            }
        } else if (!each->sealed && !opal_current_task->stop_requested) {
            if (!opal_each_dispatch(each, packet)) --each->reserved;
            opal_async_release(job);
            return; /* Transfer, rather than release, the reserved permit. */
        } else opal_std_channel_dispose(packet);
        opal_async_release(job);
    } else if (primary && job->result) {
        OpalAsyncVoidResult *out = opal_async_take_forwarded(job, 1);
        each->result.error = out->error;
        opal_async_release(job);
    } else opal_async_dispose(job);
    --each->reserved;
}

/* Stream handlers and submitted tasks share completion accounting. */
static int opal_each_drain(OpalEach *each, unsigned *budget) {
    while (each->first) {
        if (!*budget) return 0;
        --*budget;
        if (opal_async_loop_stop()) opal_each_seal(each);
        OpalAsyncTask *job = each->first;
        each->first = job->next;
        if (!each->first) each->last = NULL;
        job->next = NULL;
        opal_each_observe(each, job);
    }
    if (opal_async_loop_stop()) opal_each_seal(each);
    /* Deadline polling can detach a parked timer synchronously. Its
     * completion is already queued; no future wake is owed for it. */
    return !each->first;
}

static int32_t opal_each_publish(OpalEach *each) {
    OpalAsyncTask *owner = opal_async_owner(each);
    /* A selected failure belongs to an explicit cancelling observer. An
     * inherited stop or an assertion still displaces the checked outcome. */
    if (owner->test_failure || (owner->stop_requested &&
            (!each->result.error || opal_async_cleanup_stop()))) {
        if (each->result.error) {
            /* The selected child has already been released. Preserve its
             * ordering relative to sibling failures staged during joining. */
            uint64_t enclosing = opal_reporting_admission(each->primary_admission);
            opal_async_suppress(each->result.error);
            opal_reporting_leave(enclosing);
#ifdef OPAL_ERROR_MAX_SUPPRESSED
            opal_string_release((char *)each->result.error);
#endif
        }
        return owner->test_failure ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
    }
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    if (each->result.error) each->result.error = opal_async_finish_error((char *)each->result.error);
#endif
    if (each->checked) opal_async_publish(each, &each->result);
    else if (each->result.error) abort();
    return OPAL_ASYNC_DONE;
}

static int32_t opal_each_step(void *data) {
    OpalEach *each = data;
    if (each->limit <= 0) {
        if (!each->checked) abort();
        each->result.error = "InvalidConcurrencyLimitError";
        each->ended = 1;
    }
    unsigned budget = opal_running_queue->ready_budget;
    if (!budget) budget = OPAL_READY_BUDGET;
    if (!opal_each_drain(each, &budget)) return OPAL_ASYNC_YIELD;
    if (!each->sealed && !each->ended && !each->pull && each->reserved < each->limit) {
        ++each->reserved;
        each->pull = opal_std_channel_next(each->receiver);
        opal_async_start(each->pull);
    }
    if (each->reserved) return OPAL_ASYNC_MAP_WAIT;
    opal_each_drop(data);
    return opal_each_publish(each);
}

OpalAsyncTask *opal_std_each(OpalChannelEndpoint *receiver, int32_t limit, void *callback,
        OpalEachFactory make, void (*drop)(void *), void (*dispose)(void *), int32_t checked) {
    if (!receiver || receiver->sender || receiver->channel->reply || !make || !drop || !dispose) abort();
    OpalAsyncTask *owner = opal_async_new(sizeof(OpalEach), opal_each_step);
    OpalEach *each = opal_async_frame(owner);
    each->receiver = receiver;
    each->limit = limit;
    each->callback = callback;
    each->make = make;
    each->drop = drop;
    each->dispose = dispose;
    each->checked = checked;
    opal_async_pin_callable(owner, (const void *)make);
    opal_async_pin_callable(owner, (const void *)drop);
    opal_async_pin_callable(owner, (const void *)dispose);
    opal_async_set_cold_drop(owner, opal_each_drop);
    return owner;
}
#endif
