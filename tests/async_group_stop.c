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
static OpalChannelEndpoint *sender, *receiver;
static OpalAsyncTask *lexical;
static int drops;
static int32_t never_admitted(void *data) { (void)data; abort(); }
static void release_sender(void *data) {
    (void)data;
    assert(++drops == 1);
    opal_std_channel_release(sender);
}
static int32_t protected_member(void *data) {
    OpalAsyncTask **reply = data;
    if (!*reply) {
        opal_async_shield_enter();
        *reply = opal_std_receive_reply(receiver);
        opal_async_wait(data, *reply);
        return OPAL_ASYNC_WAIT;
    }
    OpalAsyncVoidResult *packet = opal_async_take(*reply);
    assert(packet->error && !strcmp(packet->error, "ReplyMissingError"));
    opal_async_release(*reply);
    opal_async_shield_leave();
    assert(opal_async_loop_stop());
    return OPAL_ASYNC_CANCELLED;
}
static int32_t protected_submit(void *data) {
    Owner *state = data;
    if (!state->group) {
        state->group = opal_std_group_open(1);
        OpalAsyncTask *member = opal_async_new(sizeof(OpalAsyncTask *), protected_member);
        state->pending = opal_std_group_submit(state->group, member, dispose);
    } else if (state->pending == state->group) {
        assert(state->group->cancelled);
        opal_async_release(state->group);
        return OPAL_ASYNC_CANCELLED;
    } else {
        OpalAsyncVoidResult *packet = opal_async_take(state->pending);
        if (opal_current_task->shield_depth) {
            assert(packet->error && !strcmp(packet->error, "TaskGroupClosedError"));
            opal_async_shield_leave();
            opal_async_release(state->pending);
            state->pending = opal_std_group_close(state->group, 1);
        } else {
            assert(!packet->error);
            opal_async_release(state->pending);
            opal_async_shield_enter();
            OpalAsyncTask *work = opal_async_new(1, never_admitted);
            opal_async_set_cold_drop(work, release_sender);
            state->pending = opal_std_group_submit(state->group, work, dispose);
        }
    }
    opal_async_wait(data, state->pending);
    return OPAL_ASYNC_WAIT;
}
static int32_t interrupt(void *data) {
    assert(++*(int *)data < 25);
    Owner *state = opal_async_frame(lexical);
    if (!lexical->shield_depth || state->group->state != OPAL_WAITING ||
        state->pending->state != OPAL_WAITING) return OPAL_ASYNC_YIELD;
    assert(sender->channel->reader && !drops);
    opal_async_request_stop(lexical);
    return OPAL_ASYNC_DONE;
}
static void inherited_stop(void) {
    assert(opal_std_reply_open(&sender, &receiver));
    OpalAsyncQueue queue = { .virtual_time = 1 };
    lexical = opal_async_new(sizeof(Owner), protected_submit);
    OpalAsyncTask *signal = opal_async_new(sizeof(int), interrupt);
    opal_async_schedule(&queue, lexical);
    opal_async_schedule(&queue, signal);
    opal_async_drain(&queue);
    assert(drops == 1 && lexical->cancelled && !queue.registrations.live);
    opal_async_release(lexical);
    opal_async_release(signal);
}
int main(void) {
    inherited_stop();
    OpalAsyncTask *body = opal_async_new(sizeof(Owner), expire);
    OpalAsyncTask *root = opal_async_timeout(body, 5, 0, 0, 0, dispose);
    opal_async_run_virtual(root);
    const char **error = opal_async_take(root);
    assert(*error && !strcmp(*error, "TimeoutError"));
    opal_async_release(root);
}
