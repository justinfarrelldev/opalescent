/* A peer can advance the clock and transfer without returning to the poller. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static OpalChannelEndpoint *tx, *rx;
static int writing, late, disposed;
static void dispose(void *data) {
    OpalAsyncVoidResult *result = data;
    if (result->value) opal_std_channel_dispose(result->value);
    ++disposed;
}
static OpalChannelPacket *message(void) {
    return opal_std_channel_packet(1, 1, NULL);
}
static int32_t peer(void *data) {
    if (!*(int *)data) {
        *(int *)data = 1;
        return OPAL_ASYNC_YIELD;
    }
    assert(opal_running_queue->registrations.live == 2);
    opal_running_queue->virtual_ms = late ? 5 : 4;
    if (writing) {
        OpalChannelPacket *packet = NULL;
        assert(opal_channel_pop(rx, &packet) == OPAL_CHANNEL_OK);
        opal_std_channel_dispose(packet);
    } else {
        OpalChannelPacket *packet = message();
        assert(opal_channel_push(tx, &packet) == OPAL_CHANNEL_OK);
    }
    assert(tx->channel->count == (size_t)(writing != late));
    opal_running_queue->virtual_ms = 9;
    return OPAL_ASYNC_DONE;
}
static void transfer(void) {
    OpalAsyncQueue queue = { .virtual_time = 1 };
    assert(opal_std_channel_open(1, 1, &tx, &rx));
    if (writing) {
        OpalChannelPacket *packet = message();
        assert(opal_channel_push(tx, &packet) == OPAL_CHANNEL_OK);
    }
    OpalAsyncTask *job = writing ? opal_std_channel_send(tx, message()) : opal_std_channel_next(rx);
    OpalAsyncTask *wrapper = opal_async_timeout(job, 5, sizeof(void *), offsetof(OpalAsyncVoidResult, error), 1, dispose);
    OpalAsyncTask *other = opal_async_new(sizeof(int), peer);
    opal_async_schedule(&queue, wrapper);
    opal_async_schedule(&queue, other);
    opal_async_drain(&queue);
    OpalAsyncVoidResult *result = opal_async_take(wrapper);
    if (late) assert(result->error && !strcmp(result->error, "TimeoutError"));
    else assert(!result->error);
    if (!writing && !late) {
        assert(result->value);
        opal_std_channel_dispose(result->value);
    } else assert(!result->value);
    assert(!disposed && !queue.timer_count && !queue.registrations.live);
    opal_async_release(wrapper);
    opal_async_release(other);
    opal_std_channel_release(tx);
    opal_std_channel_release(rx);
}
int main(void) {
    for (writing = 0; writing <= 1; ++writing)
        for (late = 1; late >= 0; --late) transfer();
    return 0;
}
