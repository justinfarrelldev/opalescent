/* Unending capacity-one source. The external observer, not the producer,
 * decides when to stop. Count every live heap byte in the scheduler TU;
 * allocator quarantine and shared loader internals are not live frames. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async.c"

static struct { void *address; size_t bytes; } allocations[128];
static size_t live, peak, blocks, peak_blocks;
void *__real_malloc(size_t);
void *__real_calloc(size_t, size_t);
void *__real_realloc(void *, size_t);
void __real_free(void *);

static void *track(void *address, size_t bytes) {
    assert(address && bytes && blocks < 128);
    allocations[blocks].address = address;
    allocations[blocks++].bytes = bytes;
    live += bytes;
    if (live > peak) peak = live;
    if (blocks > peak_blocks) peak_blocks = blocks;
    return address;
}
static void retire(void *address) {
    if (!address) return;
    for (size_t i = blocks; i; --i) {
        if (allocations[i-1].address != address) continue;
        live -= allocations[i-1].bytes;
        allocations[i-1] = allocations[--blocks];
        return;
    }
    abort();
}
void *__wrap_malloc(size_t bytes) { return track(__real_malloc(bytes), bytes); }
void *__wrap_calloc(size_t n, size_t size) { return track(__real_calloc(n, size), n * size); }
void *__wrap_realloc(void *old, size_t bytes) {
    retire(old);
    return track(__real_realloc(old, bytes), bytes);
}
void __wrap_free(void *address) { retire(address); __real_free(address); }

static OpalChannelEndpoint *sender;
static size_t admitted, retired, delivered, stop_after, in_flight_peak;
static void retire_item(void *data) { assert(*(size_t *)data == retired++); }
static void produce(void) {
    OpalChannelPacket *item = opal_std_channel_packet(sizeof(size_t), 0, retire_item);
    assert(item);
    memcpy(item->payload, &admitted, sizeof(admitted));
    assert(opal_channel_push(sender, &item) == OPAL_CHANNEL_OK);
}
static int32_t handle(void *data) {
    if ((*(int *)data)++ < 7) return OPAL_ASYNC_YIELD;
    ++delivered;
    return OPAL_ASYNC_DONE;
}
static OpalAsyncTask *next(void *callback, void *data) {
    assert(callback == sender && *(size_t *)data == admitted);
    size_t active = ++admitted - delivered;
    if (active > in_flight_peak) in_flight_peak = active;
    assert(active <= 3);
    produce();
    return opal_async_new(sizeof(int), handle);
}
static void release(void *data) { assert(data == sender); }
static void no_result(void *data) { (void)data; abort(); }
static int32_t drive(void *data) {
    OpalAsyncTask **group = data;
    if (!*group) {
        OpalChannelEndpoint *receiver;
        assert(opal_std_channel_open(1, sizeof(size_t), &sender, &receiver));
        produce();
        *group = opal_std_each(receiver, 3, sender, next, release, no_result, 0);
        opal_async_start_owned(*group, no_result);
    }
    if ((*group)->state != OPAL_COMPLETE) {
        if (admitted < stop_after) return OPAL_ASYNC_YIELD;
        assert(!sender->closed && !sender->channel->receiver_closed);
        opal_async_request_cancel(*group);
        opal_async_wait(data, *group);
        return OPAL_ASYNC_WAIT;
    }
    assert((*group)->cancelled && sender->channel->receiver_closed);
    assert(retired == admitted + 1 && admitted >= stop_after);
    opal_async_release(*group);
    opal_std_channel_release(sender);
    return OPAL_ASYNC_DONE;
}
static void measure(size_t items) {
    assert(!blocks && !live);
    in_flight_peak = peak = peak_blocks = delivered = retired = admitted = 0;
    stop_after = items;
    OpalAsyncTask *root = opal_async_new(sizeof(OpalAsyncTask *), drive);
    opal_async_run_virtual(root);
    opal_async_release(root);
    assert(!blocks && !live && peak && peak_blocks && in_flight_peak == 3);
    printf("continuous: %zu admitted; peak %zu bytes in %zu allocations\n", admitted, peak, peak_blocks);
}
int main(void) {
    measure(1000);
    size_t baseline = peak, count = peak_blocks;
    measure(100000);
    assert(peak == baseline && peak_blocks == count);
}
