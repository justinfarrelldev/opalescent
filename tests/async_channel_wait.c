/* Drive real scheduler registrations with deterministic local peers. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static int released[12];
static void drop(void *data) {
    int id = *(int *)data;
    assert(id > 0 && id < 12 && !released[id]);
    ++released[id];
}
static OpalAsyncTask *send_item(OpalChannelEndpoint *tx, int id, size_t charge) {
    OpalChannelPacket *packet = opal_std_channel_packet(sizeof(id), charge, drop);
    *(int *)opal_std_channel_payload(packet) = id;
    return opal_std_channel_send(tx, packet);
}
static void check(OpalAsyncTask *task, const char *error, int id) {
    OpalAsyncVoidResult *result = opal_async_take(task);
    if (error) assert(result->error && !strcmp(error, result->error));
    else assert(!result->error);
    if (id) {
        assert(result->value && *(int *)opal_std_channel_payload(result->value) == id);
        opal_std_channel_dispose(result->value);
    } else assert(!result->value);
    opal_async_release(task);
}
static OpalAsyncTask *writes[8];
static OpalChannelEndpoint *tx, *rx;
static void consume(int expected) {
    OpalChannelPacket *packet = NULL;
    assert(opal_channel_pop(rx, &packet) == OPAL_CHANNEL_OK);
    assert(*(int *)opal_std_channel_payload(packet) == expected);
    opal_std_channel_dispose(packet);
}
static int32_t control(void *unused) {
    (void)unused;
    assert(opal_running_queue->registrations.live == 5);
    char report[2048];
    opal_snapshot_format(report, sizeof(report), opal_running_queue, writes[2]);
    assert(strstr(report, "waiting to send on channel ") && strstr(report, "(1/2)"));
    assert(strstr(report, "bytes=12/16") && strstr(report, "registrations=5"));
    assert(strstr(report, "ready=0") && !strstr(report, "cycle"));
    char short_report[64];
    opal_snapshot_format(short_report, sizeof(short_report), opal_running_queue, writes[2]);
    assert(strstr(short_report, "[truncated]"));
    OpalAsyncTicket stale = writes[2]->registration;
    opal_async_request_stop(writes[2]);
    opal_async_request_stop(writes[4]);
    assert(!opal_async_lookup(opal_running_queue, stale));
    assert(opal_running_queue->registrations.live == 3);
    consume(1);
    /* The newly admitted send cannot be revoked or duplicated. */
    opal_async_request_stop(writes[3]);
    consume(3);
    consume(5);
    opal_std_channel_close(rx);
    assert(!opal_running_queue->registrations.live);
    return OPAL_ASYNC_DONE;
}
static void blocked_producers(void) {
    OpalAsyncQueue queue = {0};
    assert(opal_std_channel_open(2, 16, &tx, &rx));
    for (int i = 1; i <= 6; ++i) {
        /* A smaller message must not cut ahead of the oldest blocked send. */
        writes[i] = send_item(tx, i, i == 1 ? 12 : i == 3 || i == 2 ? 16 : 4);
        opal_async_schedule(&queue, writes[i]);
    }
    OpalAsyncTask *peer = opal_async_new(1, control);
    opal_async_schedule(&queue, peer);
    opal_async_drain(&queue);
    opal_async_release(peer);
    for (int i = 1; i <= 6; ++i) {
        if (i == 2 || i == 4) {
            assert(writes[i]->cancelled && !writes[i]->result);
            opal_async_release(writes[i]);
        } else check(writes[i], NULL, 0);
        assert(released[i] == 1);
    }
    opal_std_channel_release(tx);
    opal_std_channel_release(rx);
}
static int32_t close_rx(void *unused) {
    (void)unused;
    assert(opal_running_queue->registrations.live == 1);
    opal_std_channel_close(rx);
    return OPAL_ASYNC_DONE;
}
static void receiver_leaves(void) {
    OpalAsyncQueue q = {0};
    assert(opal_std_channel_open(1, 16, &tx, &rx));
    OpalAsyncTask *first = send_item(tx, 7, 8), *second = send_item(tx, 8, 8);
    OpalAsyncTask *closer = opal_async_new(1, close_rx);
    opal_async_schedule(&q, first);
    opal_async_schedule(&q, second);
    opal_async_schedule(&q, closer);
    opal_async_drain(&q);
    check(first, NULL, 0);
    check(second, "ReceiverClosedError", 0);
    opal_async_release(closer);
    assert(released[7] && released[8]);
    opal_std_channel_release(tx);
    opal_std_channel_release(rx);
}
static void reader_first(void) {
    OpalAsyncQueue q = {0};
    assert(opal_std_channel_open(1, 16, &tx, &rx));
    OpalAsyncTask *reader = opal_std_channel_next(rx);
    OpalAsyncTask *writer = send_item(tx, 9, 8);
    opal_async_drop_cold(send_item(tx, 10, 8));
    assert(released[10]);
    opal_async_schedule(&q, reader);
    opal_async_schedule(&q, writer);
    opal_std_channel_release(tx);
    opal_async_drain(&q);
    check(writer, NULL, 0);
    check(reader, NULL, 9);
    reader = opal_std_channel_next(rx);
    opal_async_schedule(&q, reader);
    opal_async_drain(&q);
    check(reader, NULL, 0);
    opal_std_channel_release(rx);
}
static int32_t stop_both(void *unused) {
    (void)unused;
    assert(opal_running_queue->registrations.live == 2);
    opal_async_request_stop(writes[1]);
    opal_async_request_stop(writes[2]);
    return OPAL_ASYNC_DONE;
}

static void stop_wave(void) {
    OpalAsyncQueue q = {0};
    assert(opal_std_channel_open(2, 16, &tx, &rx));
    OpalChannelPacket *first = opal_std_channel_packet(12, 12, NULL);
    assert(opal_channel_push(tx, &first) == OPAL_CHANNEL_OK);
    writes[1] = send_item(tx, 1, 16);
    writes[2] = send_item(tx, 2, 4);
    OpalAsyncTask *peer = opal_async_new(1, stop_both);
    opal_async_schedule(&q, writes[1]);
    opal_async_schedule(&q, writes[2]);
    opal_async_schedule(&q, peer);
    opal_async_drain(&q);
    assert(writes[1]->cancelled && writes[2]->cancelled);
    assert(released[1] && released[2] && tx->channel->count == 1);
    opal_async_release(writes[1]);
    opal_async_release(writes[2]);
    opal_async_release(peer);
    opal_std_channel_release(tx);
    opal_std_channel_release(rx);
}

enum { PRESSURE = 256 };
static OpalChannelEndpoint *closing;
static int32_t close_under_pressure(void *unused) {
    (void)unused;
    OpalAsyncQueue *q = opal_running_queue;
    if (!closing->closed) {
        assert(q->registrations.live == PRESSURE + 1);
        opal_std_channel_close(closing);
        assert(q->ready_count == 1 && q->registrations.live == PRESSURE);
    }
    if (closing == rx) return OPAL_ASYNC_DONE;
    if (q->registrations.live > 1) {
        assert(q->ready_count == 1);
        return OPAL_ASYNC_YIELD;
    }
    return close_rx(NULL);
}

/* A closed producer must advance even behind a different, still blocked
 * producer. The receiver case must not dispatch all writers in one turn. */
static void pressure(int receiver) {
    OpalAsyncQueue q = {0};
    assert(opal_std_channel_open(1, 16, &tx, &rx));
    OpalChannelEndpoint *other = opal_std_channel_clone_sender(tx);
    closing = receiver ? rx : tx;
    OpalChannelPacket *initial = opal_std_channel_packet(1, 1, NULL);
    assert(opal_channel_push(tx, &initial) == OPAL_CHANNEL_OK);
    OpalAsyncTask *jobs[PRESSURE + 1];
    for (int i = 0; i <= PRESSURE; ++i) {
        jobs[i] = opal_std_channel_send(i ? tx : other, opal_std_channel_packet(1, 1, NULL));
        opal_async_schedule(&q, jobs[i]);
    }
    OpalAsyncTask *closer = opal_async_new(1, close_under_pressure);
    opal_async_schedule(&q, closer);
    opal_async_drain(&q);
    for (int i = 0; i <= PRESSURE; ++i) check(jobs[i], "ReceiverClosedError", 0);
    opal_async_release(closer);
    opal_std_channel_release(other);
    opal_std_channel_release(tx);
    opal_std_channel_release(rx);
}

static void inventory(void) {
    OpalAsyncQueue q = {0};
    OpalAsyncTask *root = opal_async_new(1, close_rx);
    char report[OPAL_SNAPSHOT_BYTES];
    OpalChannelEndpoint *senders[OPAL_SNAPSHOT_TASKS + 1];
    assert(!opal_live_channels);
    for (int i = 0; i <= OPAL_SNAPSHOT_TASKS; ++i) {
        assert(opal_std_channel_open(1, 16, &senders[i], &rx));
        opal_std_channel_release(rx);
    }
    opal_snapshot_format(report, sizeof(report), &q, root);
    assert(strstr(report, "receiver=closed waiters=none") && strstr(report, "[truncated]"));
    /* Remove alternating channels out of creation order, including tail. */
    for (int i = 0; i <= OPAL_SNAPSHOT_TASKS; i += 2) opal_std_channel_release(senders[i]);
    opal_snapshot_format(report, sizeof(report), &q, root);
    assert(strstr(report, "Channel ") && !strstr(report, "[truncated]"));
    for (int i = 1; i <= OPAL_SNAPSHOT_TASKS; i += 2) opal_std_channel_release(senders[i]);
    assert(!opal_live_channels);
    opal_async_drop_cold(root);
}

int main(void) {
    inventory();
    pressure(1);
    pressure(0);
    stop_wave();
    memset(released, 0, sizeof(released));
    blocked_producers();
    receiver_leaves();
    reader_first();
    return 0;
}
