#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async.c"

static OpalChannelEndpoint *sender, *receiver;
static OpalAsyncTask *client;
static int drops;
static void release(void *data) {
    assert(*(int *)data == 42);
    ++drops;
}
static OpalChannelPacket *response(void) {
    OpalChannelPacket *packet = opal_std_channel_packet(sizeof(int), sizeof(int), release);
    *(int *)opal_std_channel_payload(packet) = 42;
    return packet;
}
static void pair(void) {
    assert(opal_std_reply_open(&sender, &receiver));
    assert(!opal_std_channel_clone_sender(sender));
    client = opal_std_receive_reply(receiver);
}
static void drop_request(void *data) {
    opal_std_channel_release(*(OpalChannelEndpoint **)data);
}
static int32_t abandon(void *unused) {
    (void)unused;
    assert(client->state == OPAL_WAITING);
    OpalChannelEndpoint *tx, *rx;
    assert(opal_std_channel_open(1, 1024, &tx, &rx));
    OpalChannelPacket *request = opal_std_channel_packet(sizeof(sender), 64, drop_request);
    *(OpalChannelEndpoint **)opal_std_channel_payload(request) = sender;
    assert(opal_channel_push(tx, &request) == OPAL_CHANNEL_OK);
    opal_std_channel_release(rx);
    opal_std_channel_release(tx);
    return OPAL_ASYNC_DONE;
}
static int32_t cancel_first(void *unused) {
    (void)unused;
    assert(client->state == OPAL_WAITING);
    opal_async_request_stop(client);
    assert(!opal_running_queue->registrations.live);
    /* No gap between disarm and receiver close, even before resumption. */
    assert(!strcmp(opal_std_send_reply(sender, response()), "ReceiverClosedError"));
    return OPAL_ASYNC_DONE;
}
static int32_t deliver_first(void *unused) {
    (void)unused;
    assert(client->state == OPAL_WAITING);
    assert(!opal_std_send_reply(sender, response()));
    opal_async_request_stop(client);
    return OPAL_ASYNC_DONE;
}
static void run(OpalAsyncResume action) {
    OpalAsyncQueue queue = {0};
    pair();
    opal_async_schedule(&queue, client);
    OpalAsyncTask *peer = opal_async_new(1, action);
    opal_async_schedule(&queue, peer);
    opal_async_drain(&queue);
    if (action == cancel_first) assert(client->cancelled && !client->result);
    else {
        OpalAsyncVoidResult *result = opal_async_take(client);
        if (action == abandon) assert(!result->value && !strcmp(result->error, "ReplyMissingError"));
        else {
            assert(!result->error && result->value);
            opal_std_channel_dispose(result->value);
        }
    }
    opal_async_release(client);
    opal_async_release(peer);
}
int main(void) {
    run(abandon);
    assert(!drops);
    run(cancel_first);
    assert(drops == 1);
    run(deliver_first);
    assert(drops == 2);
    pair();
    assert(!opal_std_send_reply(sender, response()));
    opal_async_drop_cold(client);
    assert(drops == 3);
    pair();
    opal_async_drop_cold(client);
    assert(!strcmp(opal_std_send_reply(sender, response()), "ReceiverClosedError"));
    assert(drops == 4);
    pair();
    OpalAsyncQueue q = {0};
    opal_async_schedule(&q, client);
    opal_async_request_stop(client);
    const char *error = opal_std_send_reply(sender, response());
    assert(error && !strcmp(error, "ReceiverClosedError"));
    assert(drops == 5);
    opal_async_drain(&q);
    assert(client->cancelled && !client->result);
    opal_async_release(client);
    return 0;
}
