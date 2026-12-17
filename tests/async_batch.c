/* A batch owns each child until observation, including after unlinking. */
#define _GNU_SOURCE
#include <assert.h>
#include <string.h>
#include "../runtime/opal_async.c"

static unsigned dropped, disposed, failures;

/* Short successes do not contain the trailing error slot. Void successes
 * have no packet at all. A failed packet does not own its success bytes. */
static int32_t short_success(void *data) {
    *(unsigned char *)data = 7;
    opal_async_publish(data, data);
    return OPAL_ASYNC_DONE;
}
static void take_mixed(void) {
    struct { unsigned char value; const char *error; } result = {0};
    OpalAsyncTask *tiny = opal_async_new(1, short_success);
    opal_async_run_virtual(tiny);
    opal_async_settled_take(tiny, &result, 1, offsetof(OpalAsyncVoidResult, error), 0);
    assert(result.value == 7 && !result.error);
    OpalAsyncTask *empty = opal_async_yield_now();
    opal_async_run_virtual(empty);
    OpalAsyncVoidResult out = {0};
    opal_async_settled_take(empty, &out, 0, offsetof(OpalAsyncVoidResult, error), 0);
    assert(!out.value && !out.error);
    OpalAsyncTask *failed = opal_async_sleep_ms(-1);
    failed->batch_fallible = 1;
    opal_async_run_virtual(failed);
    opal_async_settled_take(failed, &out, 0, offsetof(OpalAsyncVoidResult, error), 0);
    assert(!strcmp(out.error, "InvalidDurationError"));
}
static void prefix(void *data) { (void)data; ++dropped; }
static void dispose(void *packet) {
    const char *error = ((OpalAsyncVoidResult *)packet)->error;
    if (error) {
        assert(!strcmp(error, "InvalidDurationError"));
        ++failures;
    }
    ++disposed;
}
static OpalAsyncTask *batch(void) {
    OpalAsyncTask *job = opal_async_all_settled(3);
    opal_async_batch_push(job, opal_async_sleep_ms(500), dispose, 1);
    opal_async_batch_push(job, opal_async_sleep_ms(-1), dispose, 1);
    opal_async_batch_push(job, opal_async_sleep_ms(100), dispose, 1);
    return job;
}

typedef struct { int pc, cancel; OpalAsyncTask *job; } Observer;
static int32_t observe(void *frame) {
    Observer *body = frame;
    if (!body->pc++) {
        body->job = batch();
        opal_async_start(body->job);
        return OPAL_ASYNC_YIELD;
    }
    if (body->pc == 2) return OPAL_ASYNC_YIELD;
    if (body->pc == 3) {
        assert(opal_running_queue->timer_count == 2);
        if (body->cancel) opal_async_request_stop(body->job);
        opal_async_wait(frame, body->job);
        return OPAL_ASYNC_WAIT;
    }
    assert(!opal_running_queue->timer_count);
    if (body->cancel) {
        assert(body->job->cancelled && !body->job->result);
        assert(disposed == 1 && failures == 1);
    } else {
        assert(opal_running_queue->virtual_ms == 500);
        OpalSettled *items = *(OpalSettled **)opal_async_take(body->job);
        opal_async_release(body->job);
        OpalAsyncTask *first = opal_async_settled_next(items);
        assert(((OpalAsyncTimer *)opal_async_frame(first))->duration == 500);
        assert(!((OpalAsyncVoidResult *)opal_async_take(first))->error);
        opal_async_release(first);
        assert(!disposed);
        opal_async_settled_drop(items);
        assert(disposed == 2 && failures == 1);
        return OPAL_ASYNC_DONE;
    }
    opal_async_release(body->job);
    return OPAL_ASYNC_DONE;
}
static int32_t fail(void *data) {
    opal_async_publish_abort(data, 17);
    return OPAL_ASYNC_DONE;
}
static void abort_behind_timer(void) {
    OpalAsyncTask *job = opal_async_all_settled(2);
    opal_async_batch_push(job, opal_async_sleep_ms(60000), dispose, 1);
    opal_async_batch_push(job, opal_async_new(1, fail), dispose, 0);
    opal_async_run_virtual(job);
    assert(job->test_failure == 17 && !job->result && !job->cancelled);
    assert(!disposed); /* Stop the first member before its timer fires. */
    opal_async_release(job);
}
int main(void) {
    take_mixed();
    abort_behind_timer();
    OpalAsyncTask *cold = opal_async_all_settled(3);
    for (int i = 0; i < 2; ++i) {
        OpalAsyncTask *child = opal_async_yield_now();
        opal_async_set_cold_drop(child, prefix);
        opal_async_batch_push(cold, child, dispose, 0);
    }
    opal_async_drop_cold(cold);
    assert(dropped == 2 && !disposed);
    OpalAsyncTask *empty = opal_async_all_settled(0);
    opal_async_run_virtual(empty);
    OpalSettled *items = *(OpalSettled **)opal_async_take(empty);
    assert(!opal_async_settled_next(items));
    opal_async_settled_drop(items);
    opal_async_release(empty);
    for (int cancel = 0; cancel < 2; ++cancel) {
        disposed = failures = 0;
        OpalAsyncTask *root = opal_async_new(sizeof(Observer), observe);
        ((Observer *)opal_async_frame(root))->cancel = cancel;
        opal_async_run_virtual(root);
        opal_async_release(root);
    }
}
