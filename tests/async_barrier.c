/* The 5,000 ms deadline starts cancellation, not publication. A separate
 * controller advances virtual time and releases a shielded cleanup child. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

typedef struct { int pc; OpalAsyncTask *child; } Wait;
static OpalAsyncTask *caller, *wrapper, *body;
static int entered, held, released, cleaned, observed;

static void unexpected(void *result) { (void)result; abort(); }

static void still_waiting(void) {
    assert(caller->state == OPAL_WAITING && caller->child == wrapper);
    assert(wrapper->state == OPAL_WAITING && wrapper->child == body);
    assert(!wrapper->result && !observed && !cleaned);
}

static int32_t cleanup(void *frame) {
    (void)frame;
    assert(!opal_async_cancel_requested());
    still_waiting();
    if (!entered++) {
        assert(opal_running_queue->virtual_ms == 5000);
        opal_running_queue->virtual_ms += 10000;
    }
    if (!released) {
        ++held;
        return OPAL_ASYNC_YIELD;
    }
    ++cleaned;
    return OPAL_ASYNC_DONE;
}

static int32_t operation(void *frame) {
    Wait *wait = frame;
    switch (wait->pc++) {
    case 0:
        wait->child = opal_async_sleep_ms(60000);
        opal_async_wait(frame, wait->child);
        return OPAL_ASYNC_WAIT;
    case 1:
        assert(opal_running_queue->virtual_ms == 5000);
        assert(opal_async_child_cancelled(wait->child));
        opal_async_release(wait->child);
        opal_async_shield_enter();
        wait->child = opal_async_new(1, cleanup);
        opal_async_wait(frame, wait->child);
        return OPAL_ASYNC_WAIT;
    case 2:
        assert(cleaned == 1 && !opal_async_child_cancelled(wait->child));
        opal_async_release(wait->child);
        opal_async_shield_leave();
        assert(opal_async_cancel_requested());
        return OPAL_ASYNC_CANCELLED;
    default: abort();
    }
}

static int32_t controller(void *frame) {
    Wait *wait = frame;
    if (!wait->pc++) {
        wait->child = opal_async_sleep_ms(4999);
        opal_async_wait(frame, wait->child);
        return OPAL_ASYNC_WAIT;
    }
    assert(!((OpalAsyncVoidResult *)opal_async_take(wait->child))->error);
    opal_async_release(wait->child);
    still_waiting();
    if (wait->pc == 2) {
        assert(opal_running_queue->virtual_ms == 4999 && !body->stop_requested);
        wait->child = opal_async_sleep_ms(2);
        opal_async_wait(frame, wait->child);
        return OPAL_ASYNC_WAIT;
    }
    assert(opal_running_queue->virtual_ms == 15000 && held && body->stop_requested);
    ++released;
    return OPAL_ASYNC_DONE;
}

static int32_t call(void *frame) {
    if (!(*(int *)frame)++) {
        opal_async_wait(frame, wrapper);
        return OPAL_ASYNC_WAIT;
    }
    assert(released == 1 && cleaned == 1 && !observed);
    ++observed;
    OpalAsyncVoidResult *result = opal_async_take(wrapper);
    assert(!strcmp(result->error, "TimeoutError"));
    opal_async_release(wrapper);
    return OPAL_ASYNC_DONE;
}

int main(void) {
    OpalAsyncQueue queue = {.virtual_time = 1};
    body = opal_async_new(sizeof(Wait), operation);
    wrapper = opal_async_timeout(body, 5000, 0, offsetof(OpalAsyncVoidResult, error), 0, unexpected);
    caller = opal_async_new(sizeof(int), call);
    OpalAsyncTask *peer = opal_async_new(sizeof(Wait), controller);
    opal_async_schedule(&queue, caller);
    opal_async_schedule(&queue, peer);
    opal_async_drain(&queue);
    assert(observed == 1 && !queue.timer_count && !queue.registrations.live);
    opal_async_release(peer);
    opal_async_release(caller);
    return 0;
}
