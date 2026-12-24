#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

enum { COUNT = 4096 };
static OpalAsyncQueue owner;
static OpalAsyncTask *timers[COUNT];
static int32_t stop_waits(void *frame) {
    (void)frame;
    assert(owner.timer_count == COUNT);
    /* Permute removals to exercise both sift directions and the final leaf.
     * Leave short timers alive and ensure the heap still orders them. */
    for (size_t k = 0; k < COUNT; ++k) {
        size_t i = (k * 131) % COUNT;
        if (i % 8 == 0) continue;
        OpalAsyncTask *task = timers[i];
        OpalAsyncTicket token = task->registration;
        opal_async_request_stop(task);
        opal_async_request_stop(task);
        assert(!opal_async_lookup(&owner, token));
        assert(!opal_async_decide(&owner, token, OPAL_EVENT_COMPLETED));
        assert(task->state == OPAL_COMPLETE && task->cancelled && !task->result);
        opal_async_release(task);
        timers[i] = NULL;
    }
    assert(owner.timer_count == COUNT / 8 && owner.registrations.live == COUNT / 8);
    for (size_t i = 1; i < owner.timer_count; ++i)
        assert(!opal_timer_before(owner.timers[i], owner.timers[(i - 1) / 2]));
    return OPAL_ASYNC_DONE;
}

int main(void) {
    owner.virtual_time = 1;
    for (size_t i = 0; i < COUNT; ++i) {
        timers[i] = opal_async_sleep_ms(i % 8 ? 60000 + i : i + 1);
        opal_async_schedule(&owner, timers[i]);
    }
    OpalAsyncTask *stop = opal_async_new(1, stop_waits);
    opal_async_schedule(&owner, stop);
    opal_async_drain(&owner);
    assert(owner.virtual_ms == COUNT - 7);
    for (size_t i = 0; i < COUNT; i += 8) {
        assert(!opal_async_child_cancelled(timers[i]));
        assert(opal_async_take(timers[i]));
        opal_async_release(timers[i]);
    }
    opal_async_release(stop);
    return 0;
}
