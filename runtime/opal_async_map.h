/* Owner-local bounded admission. No producer queue: the next source
 * element is read by generated code only after its permit is reserved. */
#ifndef OPAL_ASYNC_MAP_H
#define OPAL_ASYNC_MAP_H

typedef OpalAsyncTask *(*OpalMapFactory)(void *, void *, uint64_t);
typedef void (*OpalMapDrop)(void *, void *);
typedef struct { OpalSettled *items; const char *error; } OpalMapResult;
typedef struct {
    OpalMapResult result;
    void *inputs, *callback;
    OpalMapFactory make;
    OpalMapDrop drop;
    void (*dispose)(void *);
    uint64_t length;
    int32_t limit, active, fallible, checked;
#ifdef OPAL_WORK_DOMAINS
    void *values;
    uint64_t next;
    size_t stride, alignment;
    void (*drop_elements)(void *, void ***, size_t *, size_t *);
#endif
} OpalMap;

static void opal_map_drop(void *data) {
    OpalMap *map = data;
    if (!map->drop || map->active) abort();
    map->drop(map->inputs, map->callback);
    map->drop = NULL;
    map->inputs = map->callback = NULL;
}

/* A child reaches this point only after its final cleanup. A ready owner
 * needs no second wakeup. Keep completed packets in their original slots. */
static void opal_map_completed(OpalAsyncQueue *queue, OpalAsyncTask *job) {
    OpalAsyncTask *owner = job->owner;
    OpalMap *map = opal_async_frame(owner);
    if (!map->active || job->waiter || (job->cancelled && !owner->stop_requested)) abort();
    opal_scope_detach(job);
    --map->active;
    if (job->test_failure) opal_async_request_stop(owner);
    if (owner->state == OPAL_WAITING) opal_async_schedule(queue, owner);
    else if (owner->state != OPAL_READY && owner->state != OPAL_RUNNING) abort();
}

/* The native factory has no task pointer on its assertion edge. Let the
 * mapper drain its previously admitted prefix before forwarding the abort. */
void opal_async_map_factory_abort(uint64_t failure) {
    OpalAsyncTask *owner = opal_current_task;
    if (!owner || (owner->resume != opal_map_step && owner->resume != opal_each_step) ||
        !failure || owner->test_failure) abort();
    owner->test_failure = failure;
    opal_async_request_stop(owner);
}

#ifdef OPAL_WORK_DOMAINS
/* An infallible parallel map has no observable collection of jobs. Retain
 * only a small reorder window. A stalled first job applies backpressure
 * instead of pinning a completed frame per input. Zero alignment selects
 * ordinary settlement; a zero stride with alignment one selects void. */
void opal_std_map_values(OpalAsyncTask *task, uint64_t stride, uint64_t alignment,
                         void (*drop)(void *, void ***, size_t *, size_t *)) {
    OpalMap *map = opal_async_frame(task);
    if (task->state != OPAL_COLD || task->resume != opal_map_step || map->alignment ||
        map->checked || map->fallible || map->limit <= 0 || map->limit > 6 || !alignment ||
        alignment > SIZE_MAX || stride > SIZE_MAX || map->length > SIZE_MAX) abort();
    map->stride = (size_t)stride;
    map->alignment = (size_t)alignment;
    map->drop_elements = drop;
    if (drop) opal_async_pin_callable(task, (const void *)drop);
}

/* Transfer a contiguous prefix, never reading an uninitialized result or
 * placing a borrowed pointer into the array. A worker returns local owned
 * storage, including when the original return expression was a literal. */
static void opal_map_prefix(OpalMap *map, OpalSettled *window) {
    size_t moved = 0;
    while (moved < window->count) {
        OpalAsyncTask *job = window->jobs[moved];
        if (job->state != OPAL_COMPLETE) break;
        if (job->cancelled || job->test_failure || job->owner) abort();
        if (map->stride) {
            unsigned char *data = opal_array_data(map->values, map->alignment);
            size_t index = opal_array_len(map->values);
            memcpy(data + index * map->stride, opal_async_take(job), map->stride);
            opal_array_set_len(map->values, index + 1);
        }
        opal_async_release(job);
        ++moved;
    }
    window->count -= moved;
    memmove(window->jobs, window->jobs + moved, window->count * sizeof(*window->jobs));
}

static int32_t opal_map_values_step(OpalMap *map, OpalAsyncTask *owner) {
    if (!map->result.items) {
        map->result.items = opal_settled_new((uint64_t)map->limit);
        if (map->stride) {
            map->values = opal_std_array_reserve_private(map->stride, map->alignment, 0,
                                                        (size_t)map->length, map->drop_elements);
            if (!map->values) abort();
            if (map->drop_elements) opal_rc_mark_visitor(map->values);
        }
    }
    OpalSettled *window = map->result.items;
    if (!opal_async_loop_stop()) opal_map_prefix(map, window);
    unsigned budget = opal_running_queue->ready_budget;
    if (!budget) budget = OPAL_READY_BUDGET;
    while (window->count < window->capacity && map->next < map->length) {
        if (opal_async_loop_stop()) break;
        if (!budget) return OPAL_ASYNC_YIELD;
        --budget;
        ++map->active;
        OpalAsyncTask *job = map->make(map->inputs, NULL, map->next++);
        opal_settled_append(window, job, map->dispose, 0);
        opal_async_start(job);
    }
    if (map->active) return OPAL_ASYNC_MAP_WAIT;
    opal_map_drop(map);
    if (owner->stop_requested) {
        opal_async_settled_drop(window);
        if (map->values) opal_rc_dec(map->values);
        map->values = NULL;
        map->result.items = NULL;
        return owner->test_failure ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
    }
    if (window->count) abort();
    free(window);
    map->result.items = NULL;
    if (map->values) opal_async_publish(map, &map->values);
    return OPAL_ASYNC_DONE;
}
#endif

static int32_t opal_map_step(void *data) {
    OpalAsyncTask *owner = opal_async_owner(data);
    OpalMap *map = data;
#ifdef OPAL_WORK_DOMAINS
    if (map->alignment) return opal_map_values_step(map, owner);
#endif
    if (map->limit <= 0) {
        if (!map->checked) abort();
        opal_map_drop(data);
        map->result.error = "InvalidConcurrencyLimitError";
        opal_async_publish(data, &map->result);
        return OPAL_ASYNC_DONE;
    }
    if (!map->result.items) map->result.items = opal_settled_new(map->length);
    OpalSettled *items = map->result.items;
    unsigned budget = opal_running_queue->ready_budget;
    if (!budget) budget = OPAL_READY_BUDGET;
    while (map->active < map->limit && items->count < items->capacity) {
        if (opal_async_loop_stop()) break;
        if (!budget) return OPAL_ASYNC_YIELD;
        --budget;
        ++map->active;
        OpalAsyncTask *job = map->make(map->inputs, map->callback, items->count);
        if (!job && owner->test_failure) {
            --map->active;
            break;
        }
        opal_settled_append(items, job, map->dispose, map->fallible);
        opal_async_start(job);
    }
    if (map->active) return OPAL_ASYNC_MAP_WAIT;
    opal_map_drop(data);
    if (owner->stop_requested) {
        opal_async_settled_drop(items);
        map->result.items = NULL;
        return owner->test_failure ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
    }
    items->admission = owner->admission;
    opal_async_publish(data, &map->result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_map_concurrent(void *inputs, uint64_t length, int32_t limit, void *callback,
        OpalMapFactory make, OpalMapDrop drop, void (*dispose)(void *), int32_t fallible, int32_t checked) {
    if (!make || !drop || !dispose) abort();
    OpalAsyncTask *task = opal_async_new(sizeof(OpalMap), opal_map_step);
    OpalMap *map = opal_async_frame(task);
    map->inputs = inputs;
    map->callback = callback;
    map->length = length;
    map->limit = limit;
    map->make = make;
    map->drop = drop;
    map->dispose = dispose;
    map->fallible = fallible;
    map->checked = checked;
    opal_async_pin_callable(task, (const void *)make);
    opal_async_pin_callable(task, (const void *)drop);
    opal_async_pin_callable(task, (const void *)dispose);
    opal_async_set_cold_drop(task, opal_map_drop);
    return task;
}
#endif
