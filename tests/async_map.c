/* A free permit follows completion, not the ordered result cursor. */
#define _GNU_SOURCE
#include <assert.h>
#include <string.h>
#include "../runtime/opal_async.c"

static const int32_t delays[] = {100, 5, 10, 20};
static const int64_t admissions[] = {0, 0, 5, 15};
static size_t made, released, disposed;
static int inputs, callback;
static OpalAsyncTask *make(void *values, void *fn, uint64_t index) {
    assert(values == &inputs && fn == &callback && index == made);
    assert(!released && index < 4);
    assert(opal_running_queue->virtual_ms == admissions[index]);
    ++made;
    return opal_async_sleep_ms(delays[index]);
}
static void drop(void *values, void *fn) {
    assert(values == &inputs && fn == &callback && !released);
    ++released;
}
static void dispose(void *packet) {
    assert(!((OpalAsyncVoidResult *)packet)->error);
    ++disposed;
}
static OpalAsyncTask *aborted_make(void *values, void *fn, uint64_t index) {
    if (!index) return make(values, fn, index);
    assert(index == 1);
    opal_async_map_factory_abort(71);
    return NULL;
}
static void abort_during_construction(void) {
    OpalAsyncTask *task = opal_async_map_concurrent(&inputs, 4, 2, &callback, aborted_make, drop, dispose, 1, 0);
    opal_async_run_virtual(task);
    assert(task->test_failure == 71 && !task->result && !task->cancelled);
    assert(made == 1 && released == 1 && !disposed);
    opal_async_release(task);
}
/* A construction failure after a completed prefix drains the unpublished
 * collection in its own scope, not under a zero parent admission. */
static void inspect_prefix(void *packet) {
    assert(opal_current_task->reporting == 1);
    dispose(packet);
}
static void abort_after_completion(void) {
    made = released = disposed = 0;
    OpalAsyncTask *task = opal_async_map_concurrent(&inputs, 4, 1, &callback, aborted_make, drop, inspect_prefix, 1, 0);
    opal_async_run_virtual(task);
    assert(task->test_failure == 71 && !task->result && !task->cancelled);
    assert(made == 1 && released == 1 && disposed == 1);
    opal_async_release(task);
}
static OpalAsyncTask *mapping(int32_t limit, int checked) {
    made = released = disposed = 0;
    return opal_async_map_concurrent(&inputs, 4, limit, &callback, make, drop, dispose, 1, checked);
}
static void valid(int checked) {
    OpalAsyncTask *task = mapping(2, checked);
    assert(!made);
    opal_async_run_virtual(task);
    assert(made == 4 && released == 1 && !disposed);
    void *packet = opal_async_take(task);
    OpalSettled *items = *(OpalSettled **)packet;
    if (checked) assert(!((OpalMapResult *)packet)->error);
    opal_async_release(task);
    for (size_t i = 0; i < 4; ++i) {
        OpalAsyncTask *job = opal_async_settled_next(items);
        assert(((OpalAsyncTimer *)opal_async_frame(job))->duration == delays[i]);
        assert(!((OpalAsyncVoidResult *)opal_async_take(job))->error);
        opal_async_release(job);
    }
    assert(!opal_async_settled_next(items));
    opal_async_settled_drop(items);
}
typedef struct { OpalAsyncTask *task; int park, yielded; } Observer;
static int32_t cancel(void *data) {
    Observer *observer = data;
    OpalAsyncTask **slot = &observer->task;
    if (!*slot) {
        *slot = mapping(2, 0);
        opal_async_start(*slot);
        return OPAL_ASYNC_YIELD;
    }
    if ((*slot)->state != OPAL_COMPLETE) {
        assert(made == 2 && !released);
        if (observer->park && !observer->yielded++) return OPAL_ASYNC_YIELD;
        assert(opal_running_queue->timer_count == (observer->park ? 2 : 0));
        opal_async_request_stop(*slot);
        assert(!opal_running_queue->timer_count);
        opal_async_wait(data, *slot);
        return OPAL_ASYNC_WAIT;
    }
    assert((*slot)->cancelled && made == 2 && released == 1 && !disposed);
    opal_async_release(*slot);
    return OPAL_ASYNC_DONE;
}
/* Measure admission independently of the mapper's own active counter. A job
 * counts from factory entry through complete, including suspended cleanup. */
static OpalAsyncTask *jobs[100];
static size_t peak;
static OpalAsyncTask *numbered(void *values, void *fn, uint64_t index) {
    assert(values == &inputs && fn == &callback && index == made && made < 100);
    size_t active = 1;
    for (size_t i = 0; i < made; ++i) active += jobs[i]->state != OPAL_COMPLETE;
    assert(active <= 8 && !released);
    if (active > peak) peak = active;
    jobs[made++] = opal_async_sleep_ms((int32_t)(100 - index));
    return jobs[index];
}
static void hundred(void) {
    made = released = disposed = peak = 0;
    OpalAsyncTask *task = opal_async_map_concurrent(&inputs, 100, 8, &callback, numbered, drop, dispose, 1, 0);
    assert(!made);
    opal_async_run_virtual(task);
    assert(made == 100 && peak == 8 && released == 1 && !disposed);
    OpalSettled *items = *(OpalSettled **)opal_async_take(task);
    opal_async_release(task);
    for (size_t i = 0; i < 100; ++i) {
        OpalAsyncTask *job = opal_async_settled_next(items);
        assert(job == jobs[i] && !((OpalAsyncVoidResult *)opal_async_take(job))->error);
        opal_async_release(job);
        jobs[i] = NULL;
    }
    assert(!opal_async_settled_next(items));
    opal_async_settled_drop(items);
}
int main(void) {
    abort_during_construction();
    abort_after_completion();
    hundred();
    opal_async_drop_cold(mapping(2, 0));
    assert(!made && released == 1);
    for (int limit = -1; limit <= 0; ++limit) {
        OpalAsyncTask *task = mapping(limit, 1);
        opal_async_run_virtual(task);
        OpalMapResult *out = opal_async_take(task);
        assert(!out->items && !strcmp(out->error, "InvalidConcurrencyLimitError"));
        assert(!made && released == 1);
        opal_async_release(task);
    }
    valid(0);
    valid(1);
    for (int park = 0; park < 2; ++park) {
        OpalAsyncTask *root = opal_async_new(sizeof(Observer), cancel);
        ((Observer *)opal_async_frame(root))->park = park;
        opal_async_run_virtual(root);
        opal_async_release(root);
    }
}
