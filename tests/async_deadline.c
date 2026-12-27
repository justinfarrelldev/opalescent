/* Deadline decisions are serialized by the owner, not inferred from the
 * delivery order of timer callbacks. No real sleep or wall-time assertion. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static int started, dropped, disposed;
static int64_t delay;
static const char *failure;
static int32_t work(void *data) {
    ++started;
    opal_running_queue->virtual_ms += delay;
    OpalAsyncVoidResult *packet = data;
    packet->error = failure;
    opal_async_publish(data, packet);
    return OPAL_ASYNC_DONE;
}
static void drop(void *data) { (void)data; ++dropped; }
static void dispose(void *data) {
    ++disposed;
    const char *error = ((OpalAsyncVoidResult *)data)->error;
    if (error) opal_async_suppress(error);
}
static OpalAsyncTask *bounded(OpalAsyncTask *child, int32_t duration) {
    return opal_async_timeout(child, duration, 0, offsetof(OpalAsyncVoidResult, error), 1, dispose);
}
static OpalAsyncTask *make(int32_t duration) {
    OpalAsyncTask *child = opal_async_new(sizeof(OpalAsyncVoidResult), work);
    opal_async_set_cold_drop(child, drop);
    opal_std_async_constructed(child, "inner work");
    OpalAsyncTask *wrapper = bounded(child, duration);
    opal_std_async_constructed(wrapper, "deadline");
    return wrapper;
}
static void check(OpalAsyncQueue *queue, OpalAsyncTask *wrapper, const char *expected, const char *note) {
    opal_async_schedule(queue, wrapper);
    opal_async_drain(queue);
    assert(!queue->timer_count && !queue->registrations.live);
    const char *actual = ((OpalAsyncVoidResult *)opal_async_take(wrapper))->error;
    assert(expected ? actual && !strcmp(expected, actual) : !actual);
    if (wrapper->origin) {
        const char *site = expected && !strcmp(expected, "OriginalError") ? "inner work" : "deadline";
        assert(!strcmp(wrapper->origin, site));
    }
    if (note) {
        assert(wrapper->suppressed && wrapper->suppressed->count == 1);
        assert(!strcmp(wrapper->suppressed->names[0], note));
    } else assert(!wrapper->suppressed);
    opal_async_release(wrapper);
}

/* Advance time without yielding. No timer callback can run. */
static int32_t compute(void *frame) {
    (void)frame;
    opal_running_queue->virtual_ms += 4;
    assert(!opal_async_cancel_requested());
    assert(opal_running_queue->timer_count == 2);
    ++opal_running_queue->virtual_ms;
    assert(opal_async_cancel_requested());
    assert(opal_async_cancel_requested());
    assert(opal_running_queue->timer_count == 1);
    return OPAL_ASYNC_CANCELLED;
}

static void nested_compute(OpalAsyncQueue *queue, int inner, int outer) {
    OpalAsyncTask *job = opal_async_new(1, compute);
    int64_t before = queue->virtual_ms;
    check(queue, bounded(bounded(job, inner), outer), "TimeoutError", NULL);
    assert(queue->virtual_ms == before + 5);
}

int main(void) {
    OpalAsyncQueue queue = { .virtual_time = 1, .virtual_ms = 100 };
    opal_async_drop_cold(make(1000));
    check(&queue, make(-1), "InvalidDurationError", NULL);
    check(&queue, make(0), "TimeoutError", NULL);
    assert(started == 0 && dropped == 3);
    OpalAsyncTask *later = make(5);
    queue.virtual_ms += 5000;
    delay = 4;
    check(&queue, later, NULL, NULL);
    assert(queue.virtual_ms == 5104 && started == 1);
    failure = "OriginalError";
    check(&queue, make(5), failure, NULL);
    delay = 5; /* result posted before the owner's next polling budget */
    check(&queue, make(5), "TimeoutError", failure);
    delay = 6;
    failure = NULL;
    check(&queue, make(5), "TimeoutError", NULL);
    assert(disposed == 2);
    int64_t before = queue.virtual_ms;
    check(&queue, bounded(opal_async_sleep_ms(60000), 5), "TimeoutError", NULL);
    assert(queue.virtual_ms == before + 5);
    nested_compute(&queue, 5, 100);
    nested_compute(&queue, 100, 5);
    nested_compute(&queue, 5, 5);
    queue.virtual_ms = INT64_MAX - 2;
    delay = 2;
    check(&queue, make(5), "TimeoutError", NULL);
    assert(queue.virtual_ms == INT64_MAX);
    return 0;
}
