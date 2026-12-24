/* Deterministic timing: no wall time assertions and no real sleep. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static OpalAsyncQueue queue;
static OpalAsyncTask *timer;
static int ticks;

static int32_t flood(void *frame) {
    (void)frame;
    ++ticks;
    if (ticks <= 3) ++queue.virtual_ms;
    if (queue.virtual_ms < 103) assert(timer->state == OPAL_WAITING);
    if (timer->state == OPAL_COMPLETE) return OPAL_ASYNC_DONE;
    assert(ticks < 3 + OPAL_READY_BUDGET + 2);
    return OPAL_ASYNC_YIELD;
}

int main(void) {
    queue.virtual_time = 1;
    timer = opal_async_sleep_ms(3);
    queue.virtual_ms = 100; /* Construction is not registration. */
    OpalAsyncTask *busy = opal_async_new(1, flood);
    opal_async_schedule(&queue, timer);
    opal_async_schedule(&queue, busy);
    opal_async_drain(&queue);
    assert(queue.virtual_ms == 103 && ticks >= 3);
    assert(!((OpalAsyncVoidResult *)opal_async_take(timer))->error);
    opal_async_release(timer);
    opal_async_release(busy);
    enum { COUNT = 100000 };
    OpalAsyncTask **tasks = calloc(COUNT, sizeof(*tasks));
    assert(tasks);
    for (int i = 0; i < COUNT; ++i) {
        tasks[i] = opal_async_sleep_ms(1000 - i % 1000);
        opal_async_schedule(&queue, tasks[i]);
    }
    opal_async_drain(&queue);
    assert(queue.virtual_ms == 1103 && !queue.timer_count && !queue.timers);
    for (int i = 0; i < COUNT; ++i) {
        assert(!((OpalAsyncVoidResult *)opal_async_take(tasks[i]))->error);
        opal_async_release(tasks[i]);
    }
    free(tasks);
    timer = opal_async_sleep_ms(-1);
    opal_async_schedule(&queue, timer);
    opal_async_drain(&queue);
    assert(((OpalAsyncVoidResult *)opal_async_take(timer))->error);
    assert(queue.virtual_ms == 1103);
    opal_async_release(timer);
    return 0;
}
