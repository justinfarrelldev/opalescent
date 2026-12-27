/* Cleanup is joined, even when a stop precedes registration or arrives
 * during its wait. A shield never protects earlier sibling work. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

typedef struct {
    OpalAsyncTask *cleanup, *sibling;
    int pc, stop_first, bounded;
} Owner;

static void unexpected(void *packet) { (void)packet; abort(); }

static int32_t unwind(void *frame) {
    Owner *body = frame;
    switch (body->pc++) {
    case 0:
        body->sibling = opal_async_sleep_ms(5000);
        opal_async_start_owned(body->sibling, unexpected);
        return OPAL_ASYNC_YIELD;
    case 1:
        if (body->stop_first) {
            opal_running_queue->virtual_ms += 5;
            assert(opal_async_helper_poll());
        }
        opal_async_shield_enter();
        opal_async_shield_enter();
        assert(!opal_async_helper_stopped() && !opal_async_helper_poll());
        opal_async_shield_leave();
        body->cleanup = opal_async_sleep_ms(12);
        if (body->bounded)
            body->cleanup = opal_async_timeout(body->cleanup, 8, 0,
                offsetof(OpalAsyncVoidResult, error), 1, unexpected);
        opal_async_wait(frame, body->cleanup);
        assert(!body->cleanup->deadline_owner);
        return OPAL_ASYNC_WAIT;
    case 2:
        assert(!opal_async_cancel_requested());
        assert(!opal_async_child_cancelled(body->cleanup));
        assert(opal_async_child_cancelled(body->sibling));
        const char *failure = ((OpalAsyncVoidResult *)opal_async_take(body->cleanup))->error;
        if (body->bounded) assert(failure && !strcmp(failure, "TimeoutError"));
        else assert(!failure);
        opal_async_release(body->cleanup);
        opal_async_shield_leave();
        assert(opal_async_take_helper_stop() == body->stop_first);
        assert(opal_async_cancel_requested());
        assert(opal_async_join_next() == body->sibling);
        opal_async_wait(frame, body->sibling);
        return OPAL_ASYNC_WAIT;
    case 3:
        opal_async_dispose(body->sibling);
        assert(!opal_async_join_next());
        return OPAL_ASYNC_CANCELLED;
    default: abort();
    }
}

int main(void) {
    for (int scenario = 0; scenario < 4; ++scenario) {
        int early = scenario & 1;
        int bounded = scenario >> 1;
        OpalAsyncQueue queue = { .virtual_time = 1 };
        OpalAsyncTask *job = opal_async_new(sizeof(Owner), unwind);
        ((Owner *)opal_async_frame(job))->stop_first = early;
        ((Owner *)opal_async_frame(job))->bounded = bounded;
        OpalAsyncTask *root = opal_async_timeout(job, 5, 0,
            offsetof(OpalAsyncVoidResult, error), 0, unexpected);
        opal_async_schedule(&queue, root);
        opal_async_drain(&queue);
        assert(!queue.timer_count && !queue.registrations.live);
        assert(queue.virtual_ms == (early ? 5 : 0) + (bounded ? 8 : 12));
        assert(!strcmp(((OpalAsyncVoidResult *)opal_async_take(root))->error, "TimeoutError"));
        opal_async_release(root);
    }
    return 0;
}
