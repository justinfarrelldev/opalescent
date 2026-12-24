/* A permit covers both the pull and every turn of the resulting handler.
 * Completion must wake the owner even while another pull is still parked. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async.c"

static int active, peak, made, done, dropped, closed, fail, limit;
static OpalChannelEndpoint *sender;
typedef struct { OpalAsyncVoidResult result; int number, turns; } Handler;

static int32_t handle(void *data) {
    Handler *job = data;
    if (opal_async_loop_stop()) {
        --active;
        ++done;
        return OPAL_ASYNC_CANCELLED;
    }
    if (job->turns++ < 12) return OPAL_ASYNC_YIELD;
    if (fail && job->number == 0) {
        assert(sender->channel->reader && "next pull should be parked");
        job->result.error = "HandlerError";
    }
    ++done;
    --active;
    opal_async_publish(data, &job->result);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *make(void *callback, void *value) {
    assert(callback == &made && *(int *)value == made);
    assert(active < limit && !closed);
    ++active;
    if (active > peak) peak = active;
    OpalAsyncTask *task = opal_async_new(sizeof(Handler), handle);
    ((Handler *)opal_async_frame(task))->number = made++;
    return task;
}

static void release_callback(void *callback) {
    assert(callback == &made && !active && !closed);
    ++closed;
}
static void release_item(void *value) {
    assert(*(int *)value == dropped++);
    /* No unaccounted prefetch even while the owner is busy. */
    if (!fail && limit > 0) assert(dropped - done <= limit);
}
static void dispose(void *packet) { assert(!((OpalAsyncVoidResult *)packet)->error); }

static OpalAsyncTask *prepare(int count, int permits, int failing) {
    active = peak = made = done = dropped = closed = 0;
    fail = failing;
    limit = permits;
    OpalChannelEndpoint *receiver;
    assert(opal_std_channel_open(count + 1, 65536, &sender, &receiver));
    for (int i = 0; i < count; ++i) {
        OpalChannelPacket *packet = opal_std_channel_packet(sizeof(i), 0, release_item);
        assert(packet);
        memcpy(packet->payload, &i, sizeof(i));
        assert(opal_channel_push(sender, &packet) == OPAL_CHANNEL_OK);
    }
    if (!fail) opal_std_channel_close(sender);
    return opal_std_each(receiver, permits, &made, make, release_callback, dispose, 1);
}

static void run(int count, int permits, int failing) {
    OpalAsyncTask *owner = prepare(count, permits, failing);
    opal_async_run_virtual(owner);
    OpalAsyncVoidResult *result = opal_async_take(owner);
    if (permits <= 0) assert(!made && !strcmp(result->error, "InvalidConcurrencyLimitError"));
    else if (failing) assert(!strcmp(result->error, "HandlerError"));
    else assert(!result->error && made == count && peak == (count < permits ? count : permits));
    assert(done == made && dropped == count && closed == 1);
    assert(sender->channel->receiver_closed && !sender->channel->reader);
    opal_async_release(owner);
    opal_std_channel_release(sender);
}

static void source_failure(void) {
    OpalAsyncTask *owner = prepare(1, 2, 1);
    const char *message = "SourceError";
    OpalChannelPacket *error = opal_std_channel_packet(sizeof(message), 0, NULL);
    assert(error);
    memcpy(error->payload, &message, sizeof(message));
    error->pull_error = 1;
    assert(opal_channel_push(sender, &error) == OPAL_CHANNEL_OK);
    opal_async_run_virtual(owner);
    OpalAsyncVoidResult *result = opal_async_take(owner);
    assert(result->error == message && made == 1 && done == 1 && dropped == 1 && closed == 1);
    opal_async_release(owner);
    opal_std_channel_release(sender);
}

int main(void) {
    source_failure();
    run(0, 1, 0);
    run(1000, 3, 0);
    run(1, 2, 1);
    run(3, 4, 1);
    run(2, 0, 0);
    OpalAsyncTask *cold = prepare(2, 2, 0);
    opal_async_drop_cold(cold);
    assert(!made && !done && dropped == 2 && closed == 1);
    opal_std_channel_release(sender);
}
