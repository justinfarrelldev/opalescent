/* A scoped task group is a child of the lexical owner. Only its own turn
 * admits work. Pending submitters own their cold inputs until that instant;
 * the intrusive FIFO owns no additional frame, packet or provider share. */
#ifndef OPAL_ASYNC_GROUP_H
#define OPAL_ASYNC_GROUP_H

typedef struct OpalGroupRequest OpalGroupRequest;
/* Cold operations may outlive the lexical close on an unwind path. Keep
 * only an invalidatable handle alive, never the joined task or its jobs. */
typedef struct {
    OpalAsyncTask *owner;
    size_t shares;
} OpalGroupLease;
typedef struct {
    OpalEach jobs; /* common first member, including the completion queue */
    OpalGroupRequest *first, *last;
    OpalGroupLease *lease;
    size_t queued;
    int finishing, closing;
    OpalAsyncTask *alarm;
#ifdef OPAL_WORK_DOMAINS
    OpalWorkGrace *work_grace;
#endif
    int32_t cleanup_ms;
    size_t reported;
    int expired, monitoring;
} OpalGroup;
struct OpalGroupRequest {
    OpalAsyncVoidResult result;
    OpalGroupLease *lease;
    OpalGroupRequest *previous, *next;
    OpalAsyncTask *work;
    void (*dispose)(void *);
    int submitted, waiting, rejected;
    int graceful, monitor;
    int32_t grace_ms, cleanup_ms;
};

static void opal_group_release(OpalGroupLease *lease) {
    if (!lease->shares) abort();
    if (!--lease->shares) free(lease);
}

static void opal_group_retire(void *data) {
    OpalGroup *group = data;
    if (group->first || group->last || group->queued || group->jobs.reserved || group->alarm) abort();
#ifdef OPAL_WORK_DOMAINS
    free(group->work_grace);
#endif
    group->lease->owner = NULL;
    opal_group_release(group->lease);
}

static void opal_group_reject(OpalGroupRequest *request) {
    OpalAsyncTask *work = request->work;
    request->work = NULL;
    request->rejected = 1;
    opal_async_drop_cold(work);
}

static void opal_group_drop(void *data) {
    OpalGroupRequest *request = data;
    if (request->waiting) abort();
    if (request->work) opal_group_reject(request);
    opal_group_release(request->lease);
    request->lease = NULL;
}

static void opal_group_wake(OpalAsyncQueue *queue, OpalAsyncTask *task, OpalAsyncDecision decision) {
    OpalAsyncTicket ticket = task->registration;
    if (!opal_async_decide(queue, ticket, decision)) abort();
    if (opal_async_drain_ticket(queue, ticket) != task) abort();
    opal_async_schedule(queue, task);
}

static void opal_group_remove(OpalAsyncQueue *queue, OpalGroupRequest *request, OpalAsyncDecision decision) {
    OpalGroup *group = opal_async_frame(request->lease->owner);
    if (!request->waiting || !group->queued) abort();
    --group->queued;
    if (request->previous) request->previous->next = request->next;
    else group->first = request->next;
    if (request->next) request->next->previous = request->previous;
    else group->last = request->previous;
    request->previous = request->next = NULL;
    request->waiting = 0;
    opal_group_wake(queue, opal_async_owner(request), decision);
}

/* Wake before joining. A refused input may hold a reply sender needed by
 * sibling cleanup. Its owner retires it on resumption, not reentrantly in
 * the middle of stop traversal. The request then waits only for reporting. */
static void opal_group_wake_all(void *data) {
    OpalGroup *group = data;
    while (group->first) opal_group_remove(opal_running_queue, group->first, OPAL_EVENT_COMPLETED);
}

static void opal_group_cancel(OpalAsyncQueue *queue, OpalAsyncTask *task) {
    if (task->resume == opal_group_step) opal_group_wake(queue, task, OPAL_EVENT_CANCELLED);
    else opal_group_remove(queue, opal_async_frame(task), OPAL_EVENT_CANCELLED);
}

/* A group with no children can sleep until the next submission, close or
 * inherited stop. With children, their completion is also a wake source. */
static void opal_group_notify(OpalAsyncTask *owner) {
    if (owner->state != OPAL_WAITING) return;
    opal_group_wake(opal_running_queue, owner, OPAL_EVENT_COMPLETED);
}

/* The manager owns the alarm, never the finish observer. A cancelled
 * observer cannot revoke shutdown or leave a pointer into its own frame.
 * As with timeout, an alarm is a private heap registration, not a job. */
static void opal_group_disarm(OpalGroup *group) {
    OpalAsyncTask *alarm = group->alarm;
    if (!alarm) return;
    group->alarm = NULL;
    if (!opal_running_queue->service_alarms) abort();
    --opal_running_queue->service_alarms;
    if (alarm->state == OPAL_WAITING) opal_timer_cancel(opal_running_queue, alarm);
    if (alarm->state != OPAL_COMPLETE) abort();
    opal_async_release(alarm);
}

#ifdef OPAL_WORK_DOMAINS
/* This is the same boundary as stop traversal: a fresh cleanup wait
 * masks ancestor grace, but an existing group's lexical join does not. */
static OpalAsyncTask *opal_group_work_ancestor(OpalAsyncTask *task) {
    for (; task->owner; task = task->owner) {
        OpalAsyncTask *parent = task->owner;
        if (parent->shield_depth && parent->child == task && !opal_lexical_join(task)) break;
        if (parent->resume == opal_group_step) return parent;
    }
    return NULL;
}

/* Allocate cells only for real-clock worker ancestry. A shielded wait
 * cannot change its edge before joining, so each group's outer link is
 * fixed. Its cell outlives even a borrowed link from a nested worker:
 * group retirement requires every admitted job to have been drained. */
static OpalWorkGrace *opal_group_work_grace(OpalAsyncTask *task) {
    OpalWorkGrace *grace = NULL, **link = &grace;
    for (OpalAsyncTask *owner = opal_group_work_ancestor(task); owner;
         owner = opal_group_work_ancestor(owner)) {
        OpalGroup *group = opal_async_frame(owner);
        *link = group->work_grace;
        if (*link) break;
        OpalWorkGrace *cell = calloc(1, sizeof(*cell));
        if (!cell) abort();
        OpalAsyncTimer *timer = group->alarm && !group->expired && !group->monitoring ?
            opal_async_frame(group->alarm) : NULL;
        OPAL_WORK_DEADLINE_INIT(&cell->expires_at, timer ? timer->deadline : 0);
        *link = group->work_grace = cell;
        link = &cell->outer;
    }
    return grace;
}
#endif

static void opal_group_arm(OpalGroup *group, int32_t duration) {
    if (group->alarm) abort();
    OpalAsyncTask *alarm = opal_async_sleep_ms(duration);
    group->alarm = alarm;
    ++opal_running_queue->service_alarms;
    alarm->creation_site = opal_async_owner(group)->creation_site;
    OpalAsyncTimer *timer = opal_async_frame(alarm);
    timer->deadline_owner = opal_async_owner(group);
    alarm->state = OPAL_RUNNING;
    opal_timer_park(opal_running_queue, alarm);
#ifdef OPAL_WORK_DOMAINS
    /* Reporting alarms never stop workers. Keep the one-shot grace
     * published through expiry and drain, including during stop delivery. */
    if (group->work_grace && !group->expired && !group->monitoring && !opal_running_queue->virtual_time)
        OPAL_WORK_DEADLINE_SET(&group->work_grace->expires_at, timer->deadline);
#endif
}

/* Snapshot scalar metadata only. Never hand a task pointer, provider site
 * or captured value to the diagnostic writer. A stalled sink cannot hold
 * up cleanup, and a missed report is retried at the next budget boundary. */
static void opal_group_report(OpalAsyncTask *owner) {
#ifdef OPAL_ASYNC_OUTPUT
    /* Rotate across a large tree without retaining a cursor into a job
     * which might be joined before the next alarm. */
    OpalGroup *group = opal_async_frame(owner);
    OpalAsyncTask *job = owner->first_child;
    for (size_t i = 0; i < group->reported && job; ++i) job = opal_scope_next(owner, job, 1);
    if (!job) {
        group->reported = 0;
        job = owner->first_child;
    }
    unsigned remaining = OPAL_DIAGNOSTIC_CAPACITY;
    for (; job && remaining; job = opal_scope_next(owner, job, 1)) {
        const char *resource = job->storage_job ? "storage" :
            job->resume == opal_timer_step ? "timer" :
            job->scoped_item ? "scoped peer" : job->child ? "child join" :
            job->registration.generation ? "registration" : "continuation";
        uint64_t progress = job->last_turn;
#ifdef OPAL_WORK_DOMAINS
        if (job->resume == opal_work_step) {
            const OpalWorkRequest *work = opal_async_frame(job);
            if (work->blocking && work->submitted && !work->joined) {
                resource = "blocking worker";
                /* A mailbox poll is not progress by an in-flight native call. */
                progress = work->submitted_turn;
            }
        }
#endif
        char message[192];
        snprintf(message, sizeof(message), "shutdown cleanup pending: task #%" PRIu64
                 " resource=%s last progress=turn %" PRIu64, job->diagnostic_id, resource, progress);
        opal_async_diagnostic_string(message);
        ++group->reported;
        --remaining;
    }
    if (!job) group->reported = 0;
    opal_output_trace_poll(opal_running_queue);
#else
    (void)owner;
#endif
}

static void opal_group_alarm(OpalAsyncTask *owner) {
    OpalGroup *group = opal_async_frame(owner);
    opal_group_disarm(group);
    if (!group->expired && !group->monitoring) {
        group->expired = 1;
        opal_each_seal(&group->jobs);
        opal_group_notify(owner);
    } else opal_group_report(owner);
    if (owner->first_child) opal_group_arm(group, group->cleanup_ms);
}

/* A synchronous loop can monopolize the executor through the grace
 * boundary. Resolve the closest deadline once per turn, not once per
 * backedge. No owner in this chain can detach while the leaf is running. */
static void opal_group_track(OpalAsyncQueue *queue, OpalAsyncTask *leaf, uint64_t before) {
    for (OpalAsyncTask *owner = leaf->owner; owner; owner = owner->owner) {
        if (owner->resume != opal_group_step) continue;
        OpalGroup *group = opal_async_frame(owner);
        if (!group->alarm) continue;
        OpalAsyncTimer *timer = opal_async_frame(group->alarm);
        if (timer->order < before && (!queue->service_owner || timer->deadline < queue->service_deadline)) {
            queue->service_owner = owner;
            queue->service_deadline = timer->deadline;
        }
    }
}

static void opal_group_poll_at(OpalAsyncQueue *queue, OpalAsyncTask *task, int64_t now, int timed) {
    /* An earlier reporting alarm cannot hide a due grace from the owner
     * observing an interrupted worker packet. Consider only alarms present
     * at the sample, so a reporting rearm at clock saturation cannot loop. */
    uint64_t before = queue->next_order;
    while (queue->service_owner && now >= queue->service_deadline) {
        if (timed && task->expires_at <= queue->service_deadline) {
            opal_deadline_poll_at(task, now);
            timed = 0;
        }
        OpalAsyncTask *owner = queue->service_owner;
        queue->service_owner = NULL;
        /* Stop traversal protects active cleanup waits. Do not set the
         * polling leaf's stop bit directly, even during its own turn. */
        opal_group_alarm(owner);
        opal_group_track(queue, task, before);
    }
    if (timed) opal_deadline_poll_at(task, now);
    if (queue->next_order != before) {
        queue->service_owner = NULL;
        opal_group_track(queue, task, queue->next_order);
    }
}

static void opal_group_park(OpalAsyncQueue *queue, OpalAsyncTask *task) {
    opal_async_arm(queue, task);
    task->cancel_wait = opal_group_cancel;
    if (task->resume == opal_group_step) return;
    OpalGroupRequest *request = opal_async_frame(task);
    OpalGroup *group = opal_async_frame(request->lease->owner);
    if (!request->work && !group->finishing && !group->jobs.sealed) {
        group->finishing = 1;
        opal_group_wake_all(group);
    }
    /* A reporting join never stops a dependency. Explicit shutdown can
     * replace a monitor, but no observer may postpone a grace deadline. */
    if (request->graceful && group->monitoring) {
        opal_group_disarm(group);
        group->monitoring = 0;
    }
    if (request->monitor && !group->expired && !group->alarm) {
        group->monitoring = 1;
        group->cleanup_ms = request->cleanup_ms;
        opal_group_arm(group, group->cleanup_ms);
    }
    if (request->graceful && !group->expired && !group->alarm) {
        group->cleanup_ms = request->cleanup_ms;
        if (request->grace_ms) opal_group_arm(group, request->grace_ms);
        else opal_group_alarm(request->lease->owner);
    }
    request->previous = group->last;
    if (group->last) group->last->next = request;
    else group->first = request;
    group->last = request;
    request->waiting = 1;
    ++group->queued; /* Each queued request already holds one counted lease. */
    opal_group_notify(opal_async_owner(group));
}

static int32_t opal_group_step(void *data) {
    OpalGroup *group = data;
    OpalEach *jobs = &group->jobs;
    unsigned budget = opal_running_queue->ready_budget;
    if (!budget) budget = OPAL_READY_BUDGET;
    if (!opal_each_drain(jobs, &budget)) return OPAL_ASYNC_YIELD;
    while (!jobs->sealed && !group->finishing && group->first && jobs->reserved < jobs->limit) {
        if (!budget) return OPAL_ASYNC_YIELD;
        --budget;
        OpalGroupRequest *request = group->first;
        if (!request->work) abort();
        OpalAsyncTask *submit = opal_async_owner(request);
        if (submit->deadline_owner) {
            /* Expiry unlinks the parked request synchronously and can also
             * stop this manager when the enclosing deadline is shared. */
            opal_deadline_poll(submit);
            if (opal_current_task->stop_requested) {
                opal_each_seal(jobs);
                break;
            }
            if (!request->waiting) continue;
        }
        opal_deadline_commit(submit);
        ++jobs->reserved;
        opal_async_start_owned(request->work, request->dispose);
        request->work = NULL;
        request->submitted = 1;
        opal_group_remove(opal_running_queue, request, OPAL_EVENT_COMPLETED);
    }
    if (jobs->first) return OPAL_ASYNC_YIELD;
    /* Even a busy manager must wake on stop. Its children can be shielded
     * and depend on a cold capability held by a parked submitter. */
    if (jobs->reserved || (!jobs->sealed && !group->finishing)) return OPAL_ASYNC_GROUP_WAIT;
    opal_group_disarm(group);
    opal_group_wake_all(group);
    return opal_each_publish(jobs);
}

/* A descendant cannot wait behind itself or join the group it belongs
 * to. Include older FIFO requests in the capacity check: all of them
 * must fit without waiting for any occupied slot to be released. */
static int opal_group_reentrant(OpalAsyncTask *owner, OpalGroupRequest *request) {
    for (OpalAsyncTask *task = opal_current_task->owner; task; task = task->owner) {
        if (task != owner) continue;
        OpalGroup *group = opal_async_frame(owner);
        size_t spare = (size_t)(group->jobs.limit - group->jobs.reserved);
        return !request->work || group->finishing || group->jobs.sealed || group->queued >= spare;
    }
    return 0;
}

/* The checked error is moved once. Later finish/close observations still
 * join the manager, but cannot report the same application failure twice. */
static int32_t opal_group_request(void *data) {
    OpalGroupRequest *request = data;
    OpalAsyncTask *owner = request->lease->owner;
    if (!request->submitted && opal_async_loop_stop()) {
        opal_group_drop(data);
        return OPAL_ASYNC_CANCELLED;
    }
    if (!request->submitted && !owner) {
        request->result.error = "TaskGroupClosedError";
    } else if (!request->submitted && opal_group_reentrant(owner, request)) {
        request->result.error = "TaskGroupReentryError";
    } else if ((request->graceful || request->monitor) &&
               (request->grace_ms < 0 || request->cleanup_ms <= 0)) {
        request->result.error = "InvalidDurationError";
    } else if (!request->submitted) {
        if (owner->state != OPAL_COMPLETE) {
            OpalGroup *group = opal_async_frame(owner);
            if (request->work && (group->finishing || group->jobs.sealed)) {
                opal_group_reject(request);
                /* A captured endpoint destructor can synchronously fire a
                 * shared deadline before our new ticket has been armed. */
                if (opal_async_loop_stop()) {
                    opal_group_drop(data);
                    return OPAL_ASYNC_CANCELLED;
                }
            }
            return OPAL_ASYNC_GROUP_WAIT;
        }
        if (owner->test_failure) {
            opal_group_drop(data);
            opal_current_task->test_failure = owner->test_failure;
            return OPAL_ASYNC_DONE;
        }
        if (owner->result && ((OpalAsyncVoidResult *)owner->result)->error) {
            OpalAsyncVoidResult *packet = opal_async_take_forwarded(owner, 1);
            request->result.error = packet->error;
            packet->error = NULL;
            owner->result = packet;
        } else if (request->work || request->rejected) request->result.error = "TaskGroupClosedError";
    }
    opal_group_drop(data);
    opal_async_publish(data, &request->result);
    return OPAL_ASYNC_DONE;
}

/* Only the lexical registration may attach this manager. A late success
 * still owns a cold frame and can drop it without running any user code. */
static OpalAsyncTask *opal_group_new(int32_t limit) {
    if (limit <= 0) abort();
    OpalAsyncTask *owner = opal_async_new(sizeof(OpalGroup), opal_group_step);
    OpalGroup *group = opal_async_frame(owner);
    group->lease = malloc(sizeof(*group->lease));
    if (!group->lease) abort();
    *group->lease = (OpalGroupLease){owner, 1};
    group->jobs.checked = 1;
    group->jobs.limit = limit;
    opal_async_set_cold_drop(owner, opal_group_retire);
    return owner;
}

typedef struct { OpalAsyncVoidResult result; int32_t limit; } OpalGroupAcquire;
static int32_t opal_group_acquire_step(void *data) {
    OpalGroupAcquire *acquire = data;
    if (opal_async_loop_stop()) return OPAL_ASYNC_CANCELLED;
    if (acquire->limit <= 0) acquire->result.error = "InvalidConcurrencyLimitError";
    else acquire->result.value = opal_group_new(acquire->limit);
    opal_async_publish(data, &acquire->result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_std_group_acquire(int32_t limit) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalGroupAcquire), opal_group_acquire_step);
    ((OpalGroupAcquire *)opal_async_frame(task))->limit = limit;
    return task;
}

void opal_std_group_register(OpalAsyncTask *owner) {
    if (owner->resume != opal_group_step || owner->state != OPAL_COLD) abort();
    /* Once attached, even a stop before first dispatch uses the joined
     * release path rather than retiring the lease twice. */
    owner->drop_captures = NULL;
    opal_async_start(owner);
}

OpalAsyncTask *opal_std_group_open(int32_t limit) {
    OpalAsyncTask *owner = opal_group_new(limit);
    opal_std_group_register(owner);
    return owner;
}

OpalAsyncTask *opal_std_group_submit(OpalAsyncTask *owner, OpalAsyncTask *work, void (*dispose)(void *)) {
    if (owner->resume != opal_group_step || (work && (!dispose || work->state != OPAL_COLD))) abort();
    OpalAsyncTask *task = opal_async_new(sizeof(OpalGroupRequest), opal_group_request);
    OpalGroupRequest *request = opal_async_frame(task);
    OpalGroup *group = opal_async_frame(owner);
    request->lease = group->lease;
    if (request->lease->shares == SIZE_MAX) abort();
    ++request->lease->shares;
    request->work = work;
    request->dispose = dispose;
    if (dispose) opal_async_pin_callable(task, (const void *)dispose);
    opal_async_set_cold_drop(task, opal_group_drop);
    return task;
}
OpalAsyncTask *opal_std_group_finish(OpalAsyncTask *owner) {
    return opal_std_group_submit(owner, NULL, NULL);
}
OpalAsyncTask *opal_std_group_monitor(OpalAsyncTask *owner, int32_t interval) {
    OpalAsyncTask *task = opal_std_group_finish(owner);
    OpalGroupRequest *request = opal_async_frame(task);
    request->monitor = 1;
    request->cleanup_ms = interval;
    return task;
}
OpalAsyncTask *opal_std_group_shutdown_gracefully(OpalAsyncTask *owner, int32_t grace, int32_t cleanup) {
    OpalAsyncTask *task = opal_std_group_finish(owner);
    OpalGroupRequest *request = opal_async_frame(task);
    request->graceful = 1;
    request->grace_ms = grace;
    request->cleanup_ms = cleanup;
    return task;
}
static int opal_group_closing(OpalAsyncTask *task) {
    return task->resume == opal_group_step && ((OpalGroup *)opal_async_frame(task))->closing;
}

OpalAsyncTask *opal_std_group_close(OpalAsyncTask *owner, int32_t exceptional) {
    if (owner->owner != opal_current_task || owner->resume != opal_group_step) abort();
    OpalGroup *group = opal_async_frame(owner);
    group->closing = 1;
    if (!group->finishing) {
        group->finishing = 1;
        opal_group_wake_all(group);
    }
    if (exceptional && owner->state != OPAL_COMPLETE) opal_async_request_stop(owner);
    opal_group_notify(owner);
    return owner;
}

void opal_std_group_begin_close(OpalAsyncTask *owner, int32_t exceptional) {
    OpalAsyncTask *parent = opal_current_task;
    if (!parent || !parent->shield_depth) abort();
    opal_std_group_close(owner, exceptional || parent->stop_requested || parent->test_failure);
}

const char *opal_std_group_end_close(OpalAsyncTask *owner) {
    if (!opal_group_closing(owner) || owner->owner || owner->state != OPAL_COMPLETE) abort();
    if (!owner->result) {
        opal_async_dispose(owner);
        /* The manager has detached, but a nonterminal using block may still
         * have live outer siblings. Stop them before the next unshielded
         * scope poll; consume the native failure only after the final join. */
        if (opal_current_task->test_failure) opal_async_request_stop(opal_current_task);
        return NULL;
    }
    OpalAsyncVoidResult *packet = opal_std_async_take_checked(owner, offsetof(OpalAsyncVoidResult, error));
    const char *error = packet->error;
    opal_async_release(owner);
    return error;
}
#endif
