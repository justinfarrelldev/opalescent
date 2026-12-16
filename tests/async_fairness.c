/* A seed varies the budget boundary, never FIFO order. Replay the exact
 * schedule of a permanently ready task competing with a one-shot timer. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_portability.h"
/* Advance instrumentation and virtual deadlines independently without
 * depending on machine speed or actual sleeps. */
static int64_t measured;
static int test_monotonic(int64_t *out) { *out = measured; return 0; }
#define opal_monotonic_time_ms test_monotonic
#include "../runtime/opal_async.c"
#undef opal_monotonic_time_ms

static OpalAsyncQueue queue;
static OpalAsyncTask *alarm_task;
static unsigned turns;
static int32_t flood(void *frame) {
    (void)frame;
    assert(++turns <= 10);
    if (turns == 1) {
        queue.virtual_ms += 200;
        if (queue.replay_seed == 0) measured += 20;
    }
    if (alarm_task->state == OPAL_COMPLETE) return OPAL_ASYNC_DONE;
    return OPAL_ASYNC_YIELD;
}

static unsigned simulate(uint64_t seed) {
    queue = (OpalAsyncQueue){0};
    queue.virtual_time = 1;
    queue.ready_budget = 8;
    queue.replay_seed = seed;
    queue.slow_ms = seed ? 100 : 10;
    turns = 0;
    alarm_task = opal_async_sleep_ms(1);
    OpalAsyncTask *busy = opal_async_new(1, flood);
    opal_async_schedule(&queue, alarm_task);
    opal_async_schedule(&queue, busy);
    opal_async_drain(&queue);
    if (!seed) assert(queue.slow_turns == 1 && queue.longest_ms == 20);
    else assert(!queue.slow_turns); /* Virtual clock jumps are not CPU stalls. */
    assert(opal_async_take(alarm_task));
    opal_async_release(alarm_task);
    opal_async_release(busy);
    return turns;
}

/* A single readiness sweep must not consume more than its configured batch. */
static void check_batch(void) {
    OpalAsyncQueue local = {.virtual_time = 1, .timer_batch = 2};
    OpalAsyncTask *tasks[5];
    for (int i = 0; i < 5; ++i) {
        tasks[i] = opal_async_sleep_ms(1);
        opal_async_schedule(&local, tasks[i]);
        opal_timer_park(&local, opal_async_take_ready(&local));
    }
    local.virtual_ms = 1;
    opal_timer_poll(&local);
    assert(local.timer_count == 3 && local.head == tasks[0] && local.tail == tasks[1]);
    opal_async_drain(&local);
    for (int i = 0; i < 5; ++i) {
        assert(opal_async_take(tasks[i]));
        opal_async_release(tasks[i]);
    }
}

int main(void) {
    check_batch();
    unsigned baseline = simulate(0);
    int varied = 0;
    for (uint64_t seed = 1; seed <= 32; ++seed) {
        unsigned observed = simulate(seed);
        assert(observed == simulate(seed));
        if (observed != baseline) varied = 1;
    }
    assert(varied);
}
