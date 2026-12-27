/* A cold batch owns an initialized prefix. On admission, scope membership
 * owns the jobs; each join moves a detached frame to the checked collection.
 * Keep packets in their original frames with their typed visitors and pins:
 * even equal success types can have different trailing error layouts. */
#ifndef OPAL_ASYNC_BATCH_H
#define OPAL_ASYNC_BATCH_H

typedef struct {
    size_t capacity, count, cursor;
    uint64_t admission;
    OpalAsyncTask *jobs[];
} OpalSettled;

enum { OPAL_BATCH_SETTLE, OPAL_BATCH_ALL, OPAL_BATCH_RACE, OPAL_BATCH_FIRST_SUCCESS };

typedef struct {
    OpalSettled *items;
    size_t scheduled_joins;
    size_t winner; /* One-based admission; zero until decided. */
    size_t failures; /* First-success decides exhaustion at completion, not join. */
    size_t success_bytes, error_offset, member_error_offset;
    size_t stride, alignment;
    void (*drop_elements)(void *, void ***, size_t *, size_t *);
    void (*own_element)(void *);
    int mode, fallible, nested, aborted;
    max_align_t packet[];
} OpalBatch;

static char *opal_batch_error(const OpalBatch *batch, const OpalAsyncTask *job) {
    char *error = NULL;
    if (job->batch_fallible) {
        if (!job->result) abort();
        memcpy(&error, (const unsigned char *)job->result + batch->member_error_offset, sizeof(error));
    }
    return error;
}

/* Completion order chooses the winner, independently of the input-order
 * join cursor. Publish the choice before disarming timers: cancellation
 * can complete a parked loser and reenter this callback synchronously. */
static void opal_batch_completed(OpalAsyncTask *job) {
    OpalAsyncTask *owner = job->owner;
    OpalBatch *batch = opal_async_frame(owner);
    if (job->test_failure) {
        /* Do not move the assertion until input-order disposal chooses
         * the first one. Block all application publication immediately. */
        batch->aborted = 1;
        opal_async_request_stop(owner);
        return;
    }
    if (batch->mode == OPAL_BATCH_SETTLE || batch->winner || owner->stop_requested) return;
    if (job->cancelled) abort();
    int failed = opal_batch_error(batch, job) != NULL;
    if (batch->mode == OPAL_BATCH_ALL && !failed) return;
    if (batch->mode == OPAL_BATCH_FIRST_SUCCESS && failed) {
        if (++batch->failures == batch->items->count) batch->winner = 1;
        return;
    }
    batch->winner = (size_t)job->admission;
    for (size_t i = 0; i < batch->items->count; ++i) {
        OpalAsyncTask *peer = batch->items->jobs[i];
        if (peer != job && peer->state != OPAL_COMPLETE) opal_async_request_stop(peer);
    }
}

OpalAsyncTask *opal_async_settled_next(OpalSettled *items) {
    if (items->cursor == items->count) return NULL;
    OpalAsyncTask **slot = &items->jobs[items->cursor++];
    OpalAsyncTask *job = *slot;
    if (!job || job->owner || job->state != OPAL_COMPLETE) abort();
    *slot = NULL;
    /* Rebase only when crossing into a consuming owner's admission order.
     * Before publication, a stopped batch or mapper still drains its own
     * children. Zero means no enclosing key: preserve each local ordinal so
     * completed packets and forwarded cancellation notes sort together. */
    if (items->admission) job->admission = items->admission;
    return job;
}

/* A moved element leaves a null tombstone. */
void opal_async_settled_dispose(OpalAsyncTask *job) {
    if (job) opal_async_dispose(job);
}

/* Only typed success edges may interpret a pointer as a collection. */
static void opal_settled_rebase(const void *packet, size_t bytes, uint64_t admission) {
    OpalSettled *inner;
    if (bytes != sizeof(inner)) abort();
    memcpy(&inner, packet, sizeof(inner));
    inner->admission = admission;
}

/* Normalize to a zeroed guard packet supplied by the caller. A member with
 * no error effects has no sentinel; never read past that shorter packet.
 * Copy only initialized fields and move provider pins before frame release. */
void opal_async_settled_take(OpalAsyncTask *job, void *out, uint64_t bytes, uint64_t offset, int32_t nested) {
    if (!job || job->state != OPAL_COMPLETE || job->owner || job->waiter ||
        job->cancelled || job->test_failure || bytes > offset || offset > SIZE_MAX - sizeof(char *)) abort();
    /* Snapshot the producer before retiring the member, exactly as for
     * checked await. A guard may propagate this error after suspending. */
    unsigned char *packet = NULL;
    const char *error = NULL;
    if (job->batch_fallible) {
        packet = opal_std_async_take_checked(job, offset);
        memcpy(&error, packet + offset, sizeof(error));
    } else if (job->result) packet = opal_async_take(job);
    if (error) memcpy((unsigned char *)out + offset, &error, sizeof(error));
    else if (bytes) {
        if (!packet) abort();
        memcpy(out, packet, (size_t)bytes);
        if (nested) opal_settled_rebase(packet, (size_t)bytes, job->admission);
    }
    opal_async_release(job);
}

void opal_async_settled_drop(OpalSettled *items) {
    if (!items) return;
    OpalAsyncTask *job;
    while ((job = opal_async_settled_next(items))) opal_async_dispose(job);
    free(items);
}

static void opal_batch_drop(void *data) {
    OpalBatch *batch = data;
    OpalSettled *items = batch->items;
    while (items->count) opal_async_drop_cold(items->jobs[--items->count]);
    free(items);
    batch->items = NULL;
}

#ifdef OPAL_RC_H
/* Configure the target's element ABI while the batch is cold. The array
 * itself is not allocated until every input has completed successfully. */
void opal_std_async_all_layout(OpalAsyncTask *task, uint64_t stride, uint64_t alignment,
                               uint64_t offset, void (*drop)(void *, void ***, size_t *, size_t *),
                               void (*own_element)(void *)) {
    OpalBatch *batch = opal_async_frame(task);
    if (task->state != OPAL_COLD || batch->mode != OPAL_BATCH_ALL ||
        batch->success_bytes != sizeof(void *) || stride > SIZE_MAX ||
        !alignment || alignment > SIZE_MAX || offset > SIZE_MAX - sizeof(char *)) abort();
    batch->stride = (size_t)stride;
    batch->alignment = (size_t)alignment;
    batch->member_error_offset = (size_t)offset;
    batch->drop_elements = drop;
    batch->own_element = own_element;
    if (own_element) opal_async_pin_callable(task, (const void *)own_element);
    if (drop) opal_async_pin_callable(task, (const void *)drop);
}

/* All jobs have joined. Move each success (and its provider pins) exactly
 * once. No suspension or user code runs while the array is unpublished. */
static int32_t opal_all_collect(OpalBatch *batch) {
    OpalSettled *items = batch->items;
    /* A pair of unit values has zero stride but still carries one logical
     * element per operation. Only alignment distinguishes missing layout. */
    if (!batch->alignment) abort();
    void *array = opal_std_array_reserve_private(batch->stride, batch->alignment, 0,
                                                items->count, batch->drop_elements);
    if (!array) abort();
    if (batch->drop_elements) opal_rc_mark_visitor(array);
    unsigned char *data = opal_array_data(array, batch->alignment);
    for (size_t i = 0; i < items->count; ++i) {
        OpalAsyncTask *job = items->jobs[i];
        void *packet = opal_async_take(job);
        if (batch->stride) {
            unsigned char *slot = data + i * batch->stride;
            memcpy(slot, packet, batch->stride);
            /* take() pins foreign literals to this task, not to the array.
             * Establish independent ownership before extending its prefix. */
            if (batch->own_element) batch->own_element(slot);
        }
        opal_array_set_len(array, i + 1);
        opal_async_release(job);
    }
    free(items);
    batch->items = NULL;
    opal_choice_diagnostics(opal_async_owner(batch));
    memcpy(batch->packet, &array, sizeof(array));
    opal_async_publish(batch, batch->packet);
    return OPAL_ASYNC_DONE;
}
#endif

/* Every member is detached here. Move just the initialized winner lane,
 * preserving its provider pins, and run each loser's original visitor. */
static int32_t opal_batch_finish(OpalBatch *batch) {
    OpalSettled *items = batch->items;
    char *error = NULL;
    int publish = batch->fallible;
    if (!batch->winner) {
        if (batch->mode != OPAL_BATCH_ALL) {
            /* Known empty choices are rejected at checking time. A dynamic
             * empty input decides only at activation, never construction. */
            if (items->count) abort();
            error = "EmptyBatchError";
        }
#ifdef OPAL_RC_H
        else if (batch->success_bytes) return opal_all_collect(batch);
#endif
    }
    for (size_t i = 0; i < items->count; ++i) {
        OpalAsyncTask *job = items->jobs[i];
        if (i + 1 != batch->winner) {
            opal_async_dispose(job);
            continue;
        }
        error = opal_batch_error(batch, job);
        void *packet = job->result ? opal_async_take_forwarded(job, error != NULL) : NULL;
        /* A zero-sized aggregate still has a packet that its observer must
         * take. Only an infallible void winner has no packet at all. */
        if (packet) publish = 1;
        if (!error && batch->success_bytes) {
            if (!packet) abort();
            memcpy(batch->packet, packet, batch->success_bytes);
            if (batch->nested)
                opal_settled_rebase(packet, batch->success_bytes, opal_async_owner(batch)->admission);
        }
        opal_async_release(job);
    }
    free(items);
    batch->items = NULL;
    if (error) {
        if (!batch->fallible) abort();
#ifdef OPAL_ERROR_MAX_SUPPRESSED
        error = opal_async_finish_error(error);
#endif
        memcpy((unsigned char *)batch->packet + batch->error_offset, &error, sizeof(error));
    } else {
        opal_choice_diagnostics(opal_async_owner(batch));
    }
    if (publish) opal_async_publish(batch, batch->packet);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_batch_step(void *data) {
    OpalBatch *batch = data;
    OpalSettled *items = batch->items;
    OpalAsyncTask *owner = opal_async_owner(data);
    if (!batch->scheduled_joins) {
        if (items->count != items->capacity) abort();
        for (size_t i = 0; i < items->count; ++i) opal_async_start(items->jobs[i]);
    } else {
        OpalAsyncTask *job = items->jobs[batch->scheduled_joins - 1];
        if (job->owner || job->state != OPAL_COMPLETE) abort();
        if ((job->cancelled || job->test_failure) && !owner->stop_requested && !batch->winner) abort();
    }
    if (batch->scheduled_joins < items->count) {
        opal_async_wait(data, items->jobs[batch->scheduled_joins++]);
        return OPAL_ASYNC_WAIT;
    }
    if (owner->stop_requested) {
        /* A direct cancel observes every decided packet, including checked
         * collections. Inherited stop and assertion abort displace it. */
        if (batch->winner && !batch->aborted && !opal_async_cleanup_stop())
            return opal_batch_finish(batch);
        opal_async_settled_drop(items);
        batch->items = NULL;
        return owner->test_failure ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
    }
    if (batch->mode != OPAL_BATCH_SETTLE) return opal_batch_finish(batch);
    items->admission = owner->admission;
    opal_async_publish(data, &batch->items);
    return OPAL_ASYNC_DONE;
}

static OpalSettled *opal_settled_new(uint64_t count) {
    if (count > (SIZE_MAX - sizeof(OpalSettled)) / sizeof(OpalAsyncTask *)) abort();
    OpalSettled *items = calloc(1, sizeof(OpalSettled) + (size_t)count * sizeof(OpalAsyncTask *));
    if (!items) abort();
    items->capacity = (size_t)count;
    return items;
}

OpalAsyncTask *opal_async_all_settled(uint64_t count) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalBatch), opal_batch_step);
    OpalBatch *batch = opal_async_frame(task);
    batch->items = opal_settled_new(count);
    opal_async_set_cold_drop(task, opal_batch_drop);
    return task;
}

OpalAsyncTask *opal_std_async_choose(uint64_t count, int32_t mode, uint64_t bytes,
                                     uint64_t offset, int32_t fallible, int32_t nested) {
    if (mode < OPAL_BATCH_ALL || mode > OPAL_BATCH_FIRST_SUCCESS ||
        (!count && mode != OPAL_BATCH_ALL && !fallible) || bytes > offset ||
        offset > SIZE_MAX - sizeof(OpalBatch) - sizeof(char *)) abort();
    OpalAsyncTask *task = opal_async_new(sizeof(OpalBatch) + (size_t)offset + sizeof(char *), opal_batch_step);
    OpalBatch *batch = opal_async_frame(task);
    batch->items = opal_settled_new(count);
    batch->mode = mode;
    batch->success_bytes = (size_t)bytes;
    batch->error_offset = batch->member_error_offset = (size_t)offset;
    batch->fallible = fallible;
    batch->nested = nested;
    opal_async_set_cold_drop(task, opal_batch_drop);
    return task;
}

static void opal_settled_append(OpalSettled *items, OpalAsyncTask *job, void (*dispose)(void *), int32_t fallible) {
    if (!job || job->state != OPAL_COLD || job->dispose_result || !dispose || items->count >= items->capacity) abort();
    opal_async_pin_callable(job, (const void *)dispose);
    job->dispose_result = dispose;
    job->batch_fallible = fallible;
    items->jobs[items->count++] = job;
}

void opal_async_batch_push(OpalAsyncTask *task, OpalAsyncTask *job, void (*dispose)(void *), int32_t fallible) {
    if (task->state != OPAL_COLD || task->resume != opal_batch_step || job == task) abort();
    OpalBatch *batch = opal_async_frame(task);
    opal_settled_append(batch->items, job, dispose, fallible);
}
#endif
