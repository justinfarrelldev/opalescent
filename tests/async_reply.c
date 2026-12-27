#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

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
static OpalChannelEndpoint *nested;
static int nested_drops;
static void drop_nested(void *data) {
    ++nested_drops;
    drop_request(data);
}
static void unexpected_packet(void *data) {
    (void)data;
    abort();
}
static int32_t at_deadline(void *data) {
    int *turns = data;
    if ((*turns)++ < 2) return OPAL_ASYNC_YIELD;
    assert(opal_running_queue->registrations.live == 3);
    opal_running_queue->virtual_ms = 5;
    OpalChannelPacket *packet = opal_std_channel_packet(sizeof(nested), 64, drop_nested);
    *(OpalChannelEndpoint **)opal_std_channel_payload(packet) = nested;
    (void)opal_std_send_reply(sender, packet);
    assert(!nested_drops && !opal_running_queue->registrations.live);
    return OPAL_ASYNC_DONE;
}
static void nested_deadline(void) {
    OpalAsyncQueue queue = { .virtual_time = 1 };
    pair();
    OpalChannelEndpoint *other;
    assert(opal_std_reply_open(&nested, &other));
    OpalAsyncTask *race = opal_std_async_choose(2, OPAL_BATCH_RACE, sizeof(void *), offsetof(OpalAsyncVoidResult, error), 1, 0);
    opal_async_batch_push(race, client, unexpected_packet, 1);
    opal_async_batch_push(race, opal_std_receive_reply(other), unexpected_packet, 1);
    OpalAsyncTask *root = opal_async_timeout(race, 5, sizeof(void *), offsetof(OpalAsyncVoidResult, error), 1, unexpected_packet);
    OpalAsyncTask *peer = opal_async_new(sizeof(int), at_deadline);
    opal_async_schedule(&queue, root);
    opal_async_schedule(&queue, peer);
    opal_async_drain(&queue);
    OpalAsyncVoidResult *result = opal_async_take(root);
    assert(result->error && !strcmp(result->error, "TimeoutError"));
    assert(nested_drops == 1 && !queue.registrations.live && !queue.timer_count);
    opal_async_release(root);
    opal_async_release(peer);
}
enum { REQUESTS = 257 };
static OpalChannelEndpoint *inbox;
static OpalAsyncTask *clients[REQUESTS];

static int32_t close_many(void *frame) {
    int *turns = frame;
    OpalAsyncQueue *q = opal_running_queue;
    if (!(*turns)++) {
        assert(q->registrations.live == REQUESTS);
        opal_std_channel_release(inbox);
        assert(!q->registrations.live);
        assert(q->ready_count == 0 && q->missing_count == REQUESTS);
        char report[512];
        opal_snapshot_format(report, sizeof(report), q, opal_current_task);
        assert(strstr(report, "pending missing replies=257"));
        /* Cancellation after terminal delivery cannot withdraw the outcome. */
        opal_async_request_stop(clients[REQUESTS - 1]);
    }
    /* Each turn admits at most one reader; the yielding peer cannot be
     * overtaken by the entire batch on its next turn. */
    if (*turns == 2) assert(q->missing_count == REQUESTS - 1);
    assert(*turns < 1024);
    return clients[REQUESTS - 1]->state == OPAL_COMPLETE ? OPAL_ASYNC_DONE : OPAL_ASYNC_YIELD;
}

static void reply_pressure(void) {
    OpalAsyncQueue queue = { .ready_budget = 4 };
    OpalChannelEndpoint *tx;
    assert(opal_std_channel_open(REQUESTS, REQUESTS * 64, &tx, &inbox));
    for (int i = 0; i < REQUESTS; ++i) {
        pair();
        clients[i] = client;
        opal_async_schedule(&queue, client);
        OpalChannelPacket *request = opal_std_channel_packet(sizeof(sender), 64, drop_request);
        *(OpalChannelEndpoint **)opal_std_channel_payload(request) = sender;
        assert(opal_channel_push(tx, &request) == OPAL_CHANNEL_OK);
    }
    OpalAsyncTask *closer = opal_async_new(sizeof(int), close_many);
    opal_async_schedule(&queue, closer);
    opal_async_drain(&queue);
    for (int i = 0; i < REQUESTS; ++i) {
        OpalAsyncVoidResult *result = opal_async_take(clients[i]);
        assert(!result->value && !strcmp(result->error, "ReplyMissingError"));
        opal_async_release(clients[i]);
    }
    opal_async_release(closer);
    opal_std_channel_release(tx);
    assert(!opal_live_channels && !queue.ready_count && !queue.missing_count);
    assert(!queue.missing_head && !queue.missing_tail);
}

int main(void) {
    reply_pressure();
    nested_deadline();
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
    pair();
    opal_async_schedule(&q, client);
    assert(!opal_std_send_reply(sender, response()));
    opal_async_request_stop(client);
    assert(drops == 5);
    opal_async_drain(&q);
    assert(client->cancelled && !client->result && drops == 6);
    opal_async_release(client);
    return 0;
}
