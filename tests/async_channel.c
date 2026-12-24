/* No scheduler ticks or network needed: every transition here is serialized
 * by the local executor. A retained endpoint is not a cloned sender. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static size_t live, peak, dropped;
static void drop(void *payload) {
    assert(live && *(uint64_t *)payload != UINT64_MAX);
    --live;
    ++dropped;
}

static OpalChannelPacket *message(uint64_t value, size_t bytes) {
    OpalChannelPacket *packet = opal_std_channel_packet(sizeof(value), bytes, drop);
    assert(packet);
    *(uint64_t *)opal_std_channel_payload(packet) = value;
    if (++live > peak) peak = live;
    return packet;
}

static void receive(OpalChannelEndpoint *receiver, uint64_t expected) {
    OpalChannelPacket *packet = NULL;
    assert(opal_channel_pop(receiver, &packet) == OPAL_CHANNEL_OK);
    assert(*(uint64_t *)opal_std_channel_payload(packet) == expected);
    opal_std_channel_dispose(packet);
}

static void bounded_fifo(void) {
    OpalChannelEndpoint *tx = NULL, *rx = NULL;
    assert(!opal_std_channel_open(0, 64, &tx, &rx));
    assert(!opal_std_channel_open(-1, 64, &tx, &rx));
    assert(!opal_std_channel_open(1, 0, &tx, &rx));
    assert(!tx && !rx);
    assert(!opal_std_channel_packet(SIZE_MAX, 0, drop));
    assert(opal_std_channel_open(INT32_MAX, SIZE_MAX, &tx, &rx));
    OpalChannelPacket *full = message(0, SIZE_MAX), *small = message(1, 0);
    assert(opal_channel_push(tx, &full) == OPAL_CHANNEL_OK);
    assert(opal_channel_push(tx, &small) == OPAL_CHANNEL_PENDING && small);
    receive(rx, 0);
    assert(opal_channel_push(tx, &small) == OPAL_CHANNEL_OK);
    opal_std_channel_release(rx);
    opal_std_channel_release(tx);
    assert(!live && dropped == 2);
    dropped = 0;
    assert(opal_std_channel_open(2, 64, &tx, &rx));
    OpalChannelPacket *next = NULL;
    assert(opal_channel_pop(rx, &next) == OPAL_CHANNEL_PENDING && !next);
    next = message(0, 65);
    assert(opal_channel_push(tx, &next) == OPAL_CHANNEL_OVERSIZE && next);
    opal_std_channel_dispose(next);
    next = message(1, 40);
    assert(opal_channel_push(tx, &next) == OPAL_CHANNEL_OK && !next);
    next = message(2, 25);
    assert(opal_channel_push(tx, &next) == OPAL_CHANNEL_PENDING && next);
    receive(rx, 1);
    assert(opal_channel_push(tx, &next) == OPAL_CHANNEL_OK && !next);
    next = message(3, 39);
    assert(opal_channel_push(tx, &next) == OPAL_CHANNEL_OK && !next);
    for (uint64_t i = 4; i < 100004; ++i) {
        next = message(i, 10);
        assert(opal_channel_push(tx, &next) == OPAL_CHANNEL_PENDING && next);
        receive(rx, i - 2);
        assert(opal_channel_push(tx, &next) == OPAL_CHANNEL_OK && !next);
    }
    assert(peak == 3 && live == 2);
    OpalChannelEndpoint *other = opal_std_channel_clone_sender(tx);
    assert(other && other != tx);
    opal_std_channel_retain(tx);
    opal_std_channel_close(tx);
    opal_std_channel_release(tx);
    receive(rx, 100002);
    receive(rx, 100003);
    assert(opal_channel_pop(rx, &next) == OPAL_CHANNEL_PENDING);
    next = message(100004, 64);
    assert(opal_channel_push(other, &next) == OPAL_CHANNEL_OK);
    opal_std_channel_release(other);
    receive(rx, 100004);
    assert(opal_channel_pop(rx, &next) == OPAL_CHANNEL_END && !next);
    opal_std_channel_release(tx);
    opal_std_channel_release(rx);
    assert(!live && dropped == 100005);
}

static void receiver_closed(void) {
    OpalChannelEndpoint *tx, *rx;
    assert(opal_std_channel_open(1, 64, &tx, &rx));
    OpalChannelPacket *first = message(1, 1), *second = message(2, 1);
    assert(opal_channel_push(tx, &first) == OPAL_CHANNEL_OK && !first);
    assert(opal_channel_push(tx, &second) == OPAL_CHANNEL_PENDING && second);
    opal_std_channel_close(rx);
    assert(live == 1);
    opal_std_channel_release(rx);
    assert(opal_channel_push(tx, &second) == OPAL_CHANNEL_CLOSED && second);
    opal_std_channel_dispose(second);
    opal_std_channel_release(tx);
    assert(!live && dropped == 100007);
}

int main(void) {
    bounded_fifo();
    receiver_closed();
    return 0;
}
