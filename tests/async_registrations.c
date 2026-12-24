/* Only opaque tickets cross the completion boundary. A stale provider must
 * not gain access to the task occupying a recycled slot. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

int main(void) {
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *one = opal_async_yield_now();
    opal_async_schedule(&queue, one);
    assert(opal_async_take_ready(&queue) == one);
    OpalAsyncTicket old = opal_async_arm(&queue, one);
    assert(opal_async_decide(&queue, old, OPAL_EVENT_COMPLETED));
    assert(!opal_async_decide(&queue, old, OPAL_EVENT_CANCELLED));
    assert(opal_async_drain_ticket(&queue, old) == one);
    assert(!opal_async_drain_ticket(&queue, old));
    opal_async_schedule(&queue, one);
    opal_async_drain(&queue);
    opal_async_release(one);

    OpalAsyncTask *two = opal_async_yield_now();
    opal_async_schedule(&queue, two);
    assert(opal_async_take_ready(&queue) == two);
    OpalAsyncTicket fresh = opal_async_arm(&queue, two);
    assert(fresh.index == old.index && fresh.generation != old.generation);
    assert(!opal_async_decide(&queue, old, OPAL_EVENT_COMPLETED));
    assert(!opal_async_drain_ticket(&queue, old));
    assert(!opal_async_drain_ticket(&queue, fresh));
    assert(opal_async_decide(&queue, fresh, OPAL_EVENT_CANCELLED));
    assert(!opal_async_decide(&queue, fresh, OPAL_EVENT_COMPLETED));
    assert(queue.registrations.live == 1 && two->state == OPAL_WAITING);
    assert(opal_async_drain_ticket(&queue, fresh) == two);
    assert(!queue.registrations.live);
    opal_async_schedule(&queue, two);
    opal_async_drain(&queue);
    opal_async_release(two);
    assert(!queue.registrations.slots);
    return 0;
}
