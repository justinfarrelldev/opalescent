/* A pull and the callback it constructs share one permit. Completed tasks
 * stay charged until observed, so neither input nor output grows with the
 * number of items processed. All transitions are local to the executor. */
#ifndef OPAL_ASYNC_EACH_H
#define OPAL_ASYNC_EACH_H

typedef OpalAsyncTask *(*OpalEachFactory)(void *, void *);
/* Scoped sources transfer one pointer on success. The dispatcher, not the
 * callback, owns the item until its entire handler subtree has joined. */
typedef struct {
    OpalAsyncTask *(*next)(void *);
    const char *(*seal)(void *);
    const char *(*retire)(void *);
    void (*release)(void *);
} OpalScopedSource;
typedef struct {
    OpalAsyncVoidResult result;
    OpalChannelEndpoint *receiver;
    const OpalScopedSource *scoped;
    int primary_close;
    void *source;
    void *callback;
    OpalEachFactory make;
    void (*drop)(void *), (*dispose)(void *);
    OpalAsyncTask *pull, *first, *last, *primary;
    OpalAsyncTask *producer; /* A source task is not a handler permit. */
    uint64_t primary_admission;
    int32_t limit, reserved, checked;
    int ended, sealed;
} OpalEach;

static void opal_each_drop(void *data) {
    OpalEach *each = data;
    if (each->reserved || each->first || each->pull || each->producer) abort();
    if (each->scoped) {
        if (!each->source) abort();
        each->scoped->release(each->source);
        each->source = NULL;
    } else {
        if (!each->receiver) abort();
        opal_std_channel_release(each->receiver);
        each->receiver = NULL;
    }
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
    if (each->scoped) {
        const char *error = each->scoped->seal(each->source);
        if (error) opal_async_stage_note(owner, error, OPAL_CLEANUP_NOTE);
    } else if (each->receiver) {
        /* A stream's stopped producer can still be using its source in
         * shielded cleanup. Close only after observing that child. */
        if (each->producer) opal_channel_seal_admission(each->receiver->channel);
        else opal_std_channel_close(each->receiver);
    } else opal_group_wake_all(each);
}

/* Use the now-idle ready link for one bounded completion queue. A parked
 * pull is an ordinary sibling, not the owner's exclusive wait edge. */
static void opal_each_completed(OpalAsyncQueue *queue, OpalAsyncTask *job) {
    OpalAsyncTask *owner = job->owner;
    OpalEach *each = opal_async_frame(owner);
    if ((!each->reserved && job != each->producer) || job->waiter || job->next) abort();
    if (job == each->producer && job->result) abort();
    opal_scope_detach(job);
    if (each->last) each->last->next = job;
    else each->first = job;
    each->last = job;
    OpalAsyncVoidResult *out = job->result;
    int failed = out && (out->error || (!each->scoped && job == each->pull && out->value &&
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

/* Close failures are secondary to an already selected handler/pull failure.
 * Otherwise the first close failure stops admission before the next pull. */
static void opal_each_retire(OpalEach *each, void *item, OpalAsyncTask *job) {
    const char *error = each->scoped->retire(item);
    if (!error) return;
    if (!each->sealed && !opal_current_task->stop_requested) {
        each->result.error = error;
        each->primary_admission = job->admission;
        each->primary_close = 1;
        opal_each_seal(each);
    } else {
        opal_async_stage_note(opal_async_owner(each), error, OPAL_CLEANUP_NOTE);
    }
}

static void opal_each_accept(OpalEach *each, OpalAsyncTask *pull, int primary) {
    OpalAsyncVoidResult *out = pull->result ? opal_async_take_forwarded(pull, primary) : NULL;
    if (out && out->error) {
        if (primary) each->result.error = out->error;
        else {
            uint64_t enclosing = opal_reporting_enter(pull);
            opal_async_suppress(out->error);
            opal_reporting_leave(enclosing);
        }
    } else if (!out || !out->value) each->ended = 1;
    else {
        void *item = out->value;
        out->value = NULL;
        if (!each->sealed && !opal_current_task->stop_requested) {
            OpalAsyncTask *job = each->make(each->callback, &item);
            if (job) {
                job->scoped_item = item;
                opal_async_start_owned(job, each->dispose);
                opal_async_release(pull);
                return; /* The handler now occupies the same reserved slot. */
            }
            if (!opal_current_task->test_failure) abort();
            opal_each_seal(each);
        }
        opal_each_retire(each, item, pull);
    }
    opal_async_release(pull);
    --each->reserved;
}

static void opal_each_observe(OpalEach *each, OpalAsyncTask *job) {
    if (job == each->producer) {
        if (job == each->primary) each->primary = NULL;
        each->producer = NULL;
        opal_async_dispose(job);
        if (each->sealed) opal_std_channel_close(each->receiver);
        return;
    }
    if (!each->reserved) abort();
    int primary = job == each->primary;
    if (primary) each->primary = NULL;
    if (job->scoped_item) {
        opal_each_retire(each, job->scoped_item, job);
        job->scoped_item = NULL;
    }
    if (job == each->pull) {
        each->pull = NULL;
        if (each->scoped) {
            opal_each_accept(each, job, primary);
            return;
        }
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
            opal_async_stage_note(owner, each->result.error,
                each->primary_close ? OPAL_DISPLACED_CLOSE : OPAL_CHILD_NOTE);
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
        /* Only the first validated pull may activate the source. Waiting for
         * a permit, a cold discard or an invalid limit starts no producer. */
        if (each->receiver && each->receiver->producer) {
            each->producer = opal_channel_take_producer(each->receiver);
            opal_async_start(each->producer);
        }
        each->pull = each->scoped ? each->scoped->next(each->source) : opal_std_channel_next(each->receiver);
        opal_async_start(each->pull);
    }
    if (each->reserved || each->producer) return OPAL_ASYNC_MAP_WAIT;
    opal_each_drop(data);
    return opal_each_publish(each);
}

static OpalAsyncTask *opal_each_new(int32_t limit, void *callback,
        OpalEachFactory make, void (*drop)(void *), void (*dispose)(void *), int32_t checked) {
    if (!make || !drop || !dispose) abort();
    OpalAsyncTask *owner = opal_async_new(sizeof(OpalEach), opal_each_step);
    OpalEach *each = opal_async_frame(owner);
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

OpalAsyncTask *opal_std_each(OpalChannelEndpoint *receiver, int32_t limit, void *callback,
        OpalEachFactory make, void (*drop)(void *), void (*dispose)(void *), int32_t checked) {
    if (!receiver || receiver->sender || receiver->channel->reply) abort();
    OpalAsyncTask *owner = opal_each_new(limit, callback, make, drop, dispose, checked);
    OpalEach *each = opal_async_frame(owner);
    each->receiver = receiver;
    return owner;
}
#endif
