/* Generated exits drain unobserved starts before LIFO using cleanup. A
 * group must remain attached for inherited stop, but only its lexical
 * close may join and release it. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

typedef struct { OpalAsyncTask *manager, *pending, *ordinary; int phase; } Exit;
static int exceptional, completed, cancelled;
static void dispose(void *packet) { (void)packet; abort(); }
static int32_t work(void *data) {
    if (opal_async_loop_stop()) {
        ++cancelled;
        return OPAL_ASYNC_CANCELLED;
    }
    if (++*(int *)data < 16) return OPAL_ASYNC_YIELD;
    ++completed;
    return OPAL_ASYNC_DONE;
}
static int32_t drive(void *data) {
    Exit *state = data;
    switch (state->phase++) {
        case 0:
            state->manager = opal_std_group_open(1);
            state->ordinary = opal_async_sleep_ms(60000);
            opal_async_start_owned(state->ordinary, dispose);
            state->pending = opal_std_group_submit(state->manager, opal_async_new(sizeof(int), work), dispose);
            break;
        case 1:
            assert(!((OpalAsyncVoidResult *)opal_async_take(state->pending))->error);
            opal_async_release(state->pending);
            state->pending = opal_async_join_next();
            assert(state->pending == state->ordinary && !state->manager->stop_requested);
            break;
        case 2:
            opal_async_dispose(state->pending);
            assert(!opal_async_join_next());
            opal_async_shield_enter();
            state->pending = opal_std_group_close(state->manager, exceptional == 1);
            break;
        default:
            assert(state->manager->cancelled == !!exceptional);
            if (!exceptional) assert(!((OpalAsyncVoidResult *)opal_async_take(state->manager))->error);
            opal_async_release(state->manager);
            opal_async_shield_leave();
            return opal_async_loop_stop() ? OPAL_ASYNC_CANCELLED : OPAL_ASYNC_DONE;
    }
    opal_async_wait(data, state->pending);
    return OPAL_ASYNC_WAIT;
}
static int32_t interrupt_close(void *data) {
    OpalAsyncTask *root = *(OpalAsyncTask **)data;
    if (!root->shield_depth) return OPAL_ASYNC_YIELD;
    assert(root->child && opal_group_closing(root->child));
    opal_async_request_stop(root);
    return OPAL_ASYNC_DONE;
}
int main(void) {
    for (exceptional = 0; exceptional <= 2; ++exceptional) {
        OpalAsyncTask *root = opal_async_new(sizeof(Exit), drive);
        if (exceptional == 2) {
            OpalAsyncQueue queue = { .virtual_time = 1 };
            OpalAsyncTask *signal = opal_async_new(sizeof(root), interrupt_close);
            *(OpalAsyncTask **)opal_async_frame(signal) = root;
            opal_async_schedule(&queue, root);
            opal_async_schedule(&queue, signal);
            opal_async_drain(&queue);
            assert(root->cancelled);
            opal_async_release(signal);
        } else opal_async_run_virtual(root);
        opal_async_release(root);
        assert(completed == 1 && cancelled == exceptional);
    }
    return 0;
}
