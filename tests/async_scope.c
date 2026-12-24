/* A stop follows ownership, not just the current observation. Disarm both
 * timers before delivering either cancellation and leave unrelated work live. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

typedef struct { int pc; OpalAsyncTask *a, *b; } Scope;
static OpalAsyncTask *parent;
static int32_t stop(void *data) {
    (void)data;
    Scope *s = opal_async_frame(parent);
    if (!s->a->registration.generation || !s->b->registration.generation)
        return OPAL_ASYNC_YIELD;
    assert(parent->child == s->a && !s->b->waiter);
    assert(opal_running_queue->timer_count == 2);
    opal_async_request_stop(parent);
    opal_async_request_stop(parent);
    assert(!opal_running_queue->timer_count);
    assert(s->a->stop_requested && s->b->stop_requested);
    assert(!s->a->registration.generation && !s->b->registration.generation);
    assert(!opal_async_cancel_requested());
    return OPAL_ASYNC_DONE;
}
static int32_t main_step(void *data) {
    Scope *s = data;
    switch (s->pc++) {
    case 0:
        s->a = opal_async_sleep_ms(60000);
        s->b = opal_async_sleep_ms(60000);
        opal_async_start(s->a);
        opal_async_start(s->b);
        opal_async_wait(data, s->a);
        return OPAL_ASYNC_WAIT;
    case 1:
        assert(opal_async_child_cancelled(s->a));
        opal_async_release(s->a);
        opal_async_wait(data, s->b);
        return OPAL_ASYNC_WAIT;
    default:
        assert(opal_async_child_cancelled(s->b));
        opal_async_release(s->b);
        return OPAL_ASYNC_CANCELLED;
    }
}
static int drops, resumes;
static void drop_prefix(void *data) {
    assert(!*(int *)data);
    ++drops;
}
static int32_t yielding(void *data) {
    ++resumes;
    if (!(*(int *)data)++) {
        opal_async_request_stop(opal_current_task);
        return OPAL_ASYNC_YIELD;
    }
    assert(opal_async_cancel_requested());
    return OPAL_ASYNC_CANCELLED;
}

/* A stopped first turn drops only the capture prefix. A stopped subsequent
 * turn must enter generated unwind even if no captures needed a destructor. */
static void stop_at_dispatch(int managed, int before_first_turn) {
    drops = resumes = 0;
    OpalAsyncTask *job = opal_async_new(sizeof(int), yielding);
    if (managed) opal_async_set_cold_drop(job, drop_prefix);
    if (before_first_turn) opal_async_request_stop(job);
    opal_async_run_virtual(job);
    assert(job->cancelled && !job->result && !job->drop_captures);
    assert(drops == (managed && before_first_turn));
    assert(resumes == (before_first_turn ? 0 : 2));
    opal_async_release(job);
}

int main(void) {
    for (int managed = 0; managed <= 1; ++managed) {
        stop_at_dispatch(managed, 1);
        stop_at_dispatch(managed, 0);
    }
    OpalAsyncQueue queue = {.virtual_time = 1};
    parent = opal_async_new(sizeof(Scope), main_step);
    OpalAsyncTask *peer = opal_async_new(1, stop);
    opal_async_schedule(&queue, parent);
    opal_async_schedule(&queue, peer);
    opal_async_drain(&queue);
    assert(!queue.virtual_ms && parent->cancelled && !peer->cancelled);
    opal_async_release(parent);
    opal_async_release(peer);
    return 0;
}
