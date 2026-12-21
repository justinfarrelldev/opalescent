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

typedef struct {
    OpalSettled *items;
    size_t scheduled_joins;
} OpalBatch;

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

/* Normalize to a zeroed guard packet supplied by the caller. A member with
 * no error effects has no sentinel; never read past that shorter packet.
 * Copy only initialized fields and move provider pins before frame release. */
void opal_async_settled_take(OpalAsyncTask *job, void *out, uint64_t bytes, uint64_t offset, int32_t nested) {
    if (!job || job->state != OPAL_COMPLETE || job->owner || job->waiter ||
        job->cancelled || job->test_failure || bytes > offset || offset > SIZE_MAX - sizeof(char *)) abort();
    unsigned char *packet = job->result ? opal_async_take(job) : NULL;
    const char *error = NULL;
    if (job->batch_fallible) {
        if (!packet) abort();
        memcpy(&error, packet + offset, sizeof(error));
    }
    if (error) memcpy((unsigned char *)out + offset, &error, sizeof(error));
    else if (bytes) {
        if (!packet) abort();
        memcpy(out, packet, (size_t)bytes);
        if (nested) {
            /* Only the typed success edge can identify a nested collection.
             * Its child-local ordinal has no meaning at the outer owner. */
            OpalSettled *inner;
            if (bytes != sizeof(inner)) abort();
            memcpy(&inner, packet, sizeof(inner));
            inner->admission = job->admission;
        }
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
        if ((job->cancelled || job->test_failure) && !owner->stop_requested) abort();
    }
    if (batch->scheduled_joins < items->count) {
        opal_async_wait(data, items->jobs[batch->scheduled_joins++]);
        return OPAL_ASYNC_WAIT;
    }
    if (owner->stop_requested) {
        opal_async_settled_drop(items);
        batch->items = NULL;
        return owner->test_failure ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
    }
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
