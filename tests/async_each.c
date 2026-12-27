/* A permit covers both the pull and every turn of the resulting handler.
 * Completion must wake the owner even while another pull is still parked. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static int active, peak, made, done, dropped, closed, fail, limit;
static OpalChannelEndpoint *sender;
typedef struct { OpalAsyncVoidResult result; int number, turns; } Handler;

static int32_t handle(void *data) {
    Handler *job = data;
    if (opal_async_loop_stop()) {
        if (fail == 2 && !job->number) opal_async_suppress("EarlierCleanup");
        --active;
        ++done;
        return OPAL_ASYNC_CANCELLED;
    }
    if (fail == 2 && !job->number) return OPAL_ASYNC_YIELD;
    if (job->turns++ < 12) return OPAL_ASYNC_YIELD;
    if (fail && job->number == fail - 1) {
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

typedef struct { OpalAsyncTask *group; int direct, waiting; } Parent;
static int32_t cancel_selected(void *data) {
    Parent *parent = data;
    if (!parent->group) {
        parent->group = prepare(2, 3, 2);
        opal_async_start_owned(parent->group, dispose);
        return OPAL_ASYNC_YIELD;
    }
    OpalAsyncTask *group = parent->group;
    if (!parent->waiting) {
        if (!((OpalEach *)opal_async_frame(group))->sealed) return OPAL_ASYNC_YIELD;
        assert(group->state != OPAL_COMPLETE);
        if (parent->direct) opal_async_request_cancel(group);
        else opal_async_request_stop(opal_current_task);
        parent->waiting = 1;
        opal_async_wait(data, group);
        return OPAL_ASYNC_WAIT;
    }
    assert(done == 2 && closed == 1 && sender->channel->receiver_closed);
    if (parent->direct) {
        char *error = opal_async_cancel_result(group, offsetof(OpalAsyncVoidResult, error));
        assert(error && !strcmp(error, "HandlerError"));
    } else {
        assert(group->cancelled && group->suppressed && group->suppressed->count == 2);
        assert(!strcmp(group->suppressed->names[0], "EarlierCleanup"));
        assert(!strcmp(group->suppressed->names[1], "HandlerError"));
    }
    opal_async_release(group);
    opal_std_channel_release(sender);
    return parent->direct ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
}

static int producer_turns, producer_drops;
static void discard_source(void *data) {
    (void)data;
    ++producer_drops;
}

static int32_t finish_source(void *data) {
    (void)data;
    /* End of input and producer completion are different events. */
    assert(!sender->channel->receiver_closed && !opal_current_task->stop_requested);
    if (!producer_turns) opal_std_channel_close(sender);
    return ++producer_turns < 20 ? OPAL_ASYNC_YIELD : OPAL_ASYNC_DONE;
}

static void source_lifecycle(int permits) {
    producer_turns = producer_drops = 0;
    OpalAsyncTask *owner = prepare(0, permits, 1);
    OpalEach *each = opal_async_frame(owner);
    OpalAsyncTask *producer = opal_async_new(1, finish_source);
    opal_async_set_cold_drop(producer, discard_source);
    each->receiver->producer = producer;
    opal_async_run_virtual(owner);
    OpalAsyncVoidResult *result = opal_async_take(owner);
    if (permits) assert(!result->error && producer_turns == 20 && !producer_drops);
    else assert(!strcmp(result->error, "InvalidConcurrencyLimitError") && !producer_turns && producer_drops == 1);
    assert(!made && !each->producer && !each->reserved && closed && sender->channel->receiver_closed);
    opal_async_release(owner);
    opal_std_channel_release(sender);
}

int main(void) {
    source_lifecycle(0);
    source_lifecycle(1);
    for (int direct = 1; direct >= 0; --direct) {
        OpalAsyncTask *parent = opal_async_new(sizeof(Parent), cancel_selected);
        ((Parent *)opal_async_frame(parent))->direct = direct;
        opal_async_run_virtual(parent);
        opal_async_release(parent);
    }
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
    return 0;
}
