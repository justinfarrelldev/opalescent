/* Stop may synchronously enqueue the last completion or leave every
 * sibling parked on a protected cleanup. Neither case may lose a wake. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async.c"

static void dispose(void *data) { (void)data; abort(); }
typedef struct { OpalAsyncTask *group, *pending; } Owner;
static int32_t expire(void *data) {
    Owner *state = data;
    if (!state->group) {
        state->group = opal_std_group_open(1);
        state->pending = opal_std_group_submit(state->group, opal_async_sleep_ms(60000), dispose);
    } else if (state->pending != state->group) {
        assert(!((OpalAsyncVoidResult *)opal_async_take(state->pending))->error);
        opal_async_release(state->pending);
        assert(state->group->first_child && state->group->first_child->state == OPAL_WAITING);
        state->pending = opal_std_group_close(state->group, 0);
        opal_running_queue->virtual_ms = 5;
    } else {
        assert(state->group->cancelled && opal_async_loop_stop());
        opal_async_release(state->group);
        return OPAL_ASYNC_CANCELLED;
    }
    opal_async_wait(data, state->pending);
    return OPAL_ASYNC_WAIT;
}
int main(void) {
    OpalAsyncTask *body = opal_async_new(sizeof(Owner), expire);
    OpalAsyncTask *root = opal_async_timeout(body, 5, 0, 0, 0, dispose);
    opal_async_run_virtual(root);
    const char **error = opal_async_take(root);
    assert(*error && !strcmp(*error, "TimeoutError"));
    opal_async_release(root);
}
