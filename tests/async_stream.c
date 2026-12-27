/* Supply a bounded stream to the generated public consumer without exposing
 * a fixture constructor in the standard library or ordinary runtime. */
#include <assert.h>
extern OpalAsyncTask *consume(OpalChannelOwner *);
extern OpalAsyncTask *first_only(OpalChannelOwner *);
extern OpalAsyncTask *exhaust(OpalChannelOwner *);
extern OpalAsyncTask *body_failure(OpalChannelOwner *, _Bool);
extern OpalAsyncTask *joined_first(OpalChannelOwner *, OpalChannelOwner *);
extern OpalAsyncTask *joined_handlers(OpalChannelOwner *, OpalChannelOwner *);

typedef struct {
    OpalChannelOwner *sender;
    OpalAsyncTask *blocked;
    OpalChannel *notification;
} Producer;
static int cleaning, barrier, retired, shield_send;

static void retire_producer(void *data) {
    Producer *producer = data;
    assert(!producer->blocked && !retired);
    opal_rc_dec(producer->sender);
    ++retired;
}

static int32_t publish_until_stopped(void *data) {
    Producer *producer = data;
    assert(!producer->notification->count);
    if (!producer->blocked && !cleaning) {
        /* The first item was supplied before activation. Its pull makes room
         * for a second. Park on the third while the consumer still owns #1. */
        OpalChannel *channel = producer->sender->endpoint->channel;
        if (channel->count) return OPAL_ASYNC_YIELD;
        char *second = opal_string_alloc(8);
        strcpy(second, "second");
        OpalChannelPacket *packet = opal_std_channel_packet(sizeof(second), 8, opal_channel_drop_string);
        memcpy(packet->payload, &second, sizeof(second));
        assert(opal_channel_push(producer->sender->endpoint, &packet) == OPAL_CHANNEL_OK);
        char *third = opal_string_alloc(8);
        strcpy(third, "third");
        producer->blocked = opal_std_channel_offer_string(producer->sender, third);
        if (shield_send == 1) opal_async_shield_enter();
        opal_async_wait(data, producer->blocked);
        return OPAL_ASYNC_WAIT;
    }
    if (producer->blocked) {
        assert(opal_current_task->stop_requested);
        if (shield_send && opal_current_task->shield_depth) {
            assert(!producer->blocked->cancelled);
            OpalAsyncVoidResult *reply = opal_async_take(producer->blocked);
            assert(reply->error && !strcmp(reply->error, "ReceiverClosedError"));
            opal_async_shield_leave();
        } else {
            assert(producer->blocked->cancelled);
            if (shield_send == 2) {
                opal_async_release(producer->blocked);
                opal_async_shield_enter();
                char *final = opal_string_alloc(8);
                strcpy(final, "final");
                producer->blocked = opal_std_channel_offer_string(producer->sender, final);
                opal_async_wait(data, producer->blocked);
                return OPAL_ASYNC_WAIT;
            }
        }
        opal_async_release(producer->blocked);
        producer->blocked = NULL;
        cleaning = 1;
    }
    assert(!producer->sender->endpoint->channel->receiver_closed);
    assert(producer->sender->endpoint->channel->count == 1);
    if (!barrier) return OPAL_ASYNC_YIELD;
    retire_producer(data);
    return OPAL_ASYNC_CANCELLED;
}

static int32_t release_cleanup(void *data) {
    int *turn = data;
    assert(++*turn < 32);
    if (!cleaning) return OPAL_ASYNC_YIELD;
    barrier = 1;
    return OPAL_ASYNC_DONE;
}

static void supply(OpalChannelOwner *sender, const char *word) {
    char *owned = opal_string_alloc(strlen(word) + 1);
    assert(owned);
    strcpy(owned, word);
    OpalAsyncTask *send = opal_std_channel_offer_string(sender, owned);
    opal_async_run(send);
    assert(!((OpalAsyncVoidResult *)opal_async_take(send))->error);
    opal_async_release(send);
}

static void discard_consumer(void) {
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 1, 0);
    assert(!pair.error);
    supply(pair.sender, "unread");
    OpalAsyncTask *consumer = consume(pair.receiver);
    opal_rc_dec(pair.receiver);
    OpalChannel *channel = pair.sender->endpoint->channel;
    assert(channel->count == 1 && !channel->receiver_closed);
    opal_async_drop_cold(consumer);
    assert(!channel->count && channel->receiver_closed);
    opal_rc_dec(pair.sender);
}

/* An error is neither an item nor EOF. The consumer should close on its
 * error edge, dropping the unread suffix before propagating the error. */
static void failed_pull(int early) {
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 3, 0);
    assert(!pair.error);
    supply(pair.sender, "before");
    char *error = opal_string_alloc(32);
    assert(error);
    strcpy(error, early ? "InvalidChannelCapacityError" : "ParseError");
    OpalAsyncTask *send = opal_std_stream_offer_error(pair.sender, error);
    opal_async_run(send);
    assert(!((OpalAsyncVoidResult *)opal_async_take(send))->error);
    opal_async_release(send);
    supply(pair.sender, "unread");
    OpalAsyncTask *consumer = early ? first_only(pair.receiver) : consume(pair.receiver);
    opal_rc_dec(pair.receiver);
    opal_async_run(consumer);
    OpalAsyncVoidResult *result = opal_async_take(consumer);
    if (early) assert(!result->error);
    else assert(result->error && !strcmp(result->error, "ParseError"));
    assert(pair.sender->endpoint->channel->receiver_closed);
    assert(!pair.sender->endpoint->channel->count);
    opal_string_release((char *)result->error);
    opal_async_release(consumer);
    opal_rc_dec(pair.sender);
}

static void producer_backed(int discard, int concurrent) {
    OpalChannelPair stream, signal;
    opal_std_channel_create(&stream, 1, 0);
    opal_std_channel_create(&signal, 1, 1);
    supply(stream.sender, "first");
    retired = cleaning = barrier = 0;
    OpalAsyncTask *task = opal_async_new(sizeof(Producer), publish_until_stopped);
    Producer *producer = opal_async_frame(task);
    producer->sender = stream.sender;
    producer->notification = signal.receiver->endpoint->channel;
    opal_async_set_cold_drop(task, retire_producer);
    opal_std_stream_bind(stream.receiver, task);
    OpalAsyncTask *consumer = concurrent ? joined_handlers(stream.receiver, signal.sender) :
                                          joined_first(stream.receiver, signal.sender);
    if (discard || concurrent) opal_rc_dec(stream.receiver);
    opal_rc_dec(signal.sender);
    if (discard) {
        opal_async_drop_cold(consumer);
        assert(retired && !cleaning && !barrier);
    } else {
        OpalAsyncQueue q = {0};
        OpalAsyncTask *gate = opal_async_new(sizeof(int), release_cleanup);
        opal_async_schedule(&q, consumer);
        opal_async_schedule(&q, gate);
        opal_async_drain(&q);
        assert(cleaning && barrier && retired && !q.registrations.live);
        if (!concurrent) {
            assert(stream.receiver->endpoint->closed && !stream.receiver->endpoint->channel->count);
            opal_rc_dec(stream.receiver);
        }
        assert(!((OpalAsyncVoidResult *)opal_async_take(consumer))->error);
        OpalChannelPacket *packet = signal.receiver->endpoint->channel->head;
        assert(packet);
        const char *reply = *(char **)packet->payload;
        if (concurrent) assert(strstr(reply, "invalid digit"));
        else assert(!strcmp(reply, "first"));
        opal_async_release(consumer);
        opal_async_release(gate);
    }
    opal_rc_dec(signal.receiver);
    assert(!opal_live_channels);
}

static int tail_turns, cancel_join;
static int32_t finish_after_eof(void *data) {
    Producer *producer = data;
    assert(!producer->sender->endpoint->channel->receiver_closed);
    if (cancel_join && tail_turns == 8) {
        OpalAsyncTask *consumer = opal_current_task->owner;
        assert(consumer->child == opal_current_task && consumer->shield_depth);
        opal_async_request_stop(consumer);
        assert(opal_current_task->stop_requested);
        retire_producer(data);
        return OPAL_ASYNC_CANCELLED;
    }
    assert(!opal_current_task->stop_requested);
    if (!tail_turns) opal_std_channel_close(producer->sender->endpoint);
    if (++tail_turns < 16) return OPAL_ASYNC_YIELD;
    retire_producer(data);
    return OPAL_ASYNC_DONE;
}

static void exhaust_source(int cancel) {
    cancel_join = cancel;
    OpalChannelPair stream;
    opal_std_channel_create(&stream, 1, 0);
    retired = tail_turns = 0;
    OpalAsyncTask *task = opal_async_new(sizeof(Producer), finish_after_eof);
    ((Producer *)opal_async_frame(task))->sender = stream.sender;
    opal_async_set_cold_drop(task, retire_producer);
    opal_std_stream_bind(stream.receiver, task);
    OpalAsyncTask *consumer = exhaust(stream.receiver);
    opal_rc_dec(stream.receiver);
    opal_async_run(consumer);
    assert(consumer->cancelled == cancel && retired == 1 && !opal_live_channels);
    assert(tail_turns == (cancel ? 8 : 16));
    opal_async_release(consumer);
}

static int32_t report_stop(void *data) {
    if (!opal_current_task->stop_requested) return OPAL_ASYNC_YIELD;
    opal_async_suppress("SourceCleanup");
    retire_producer(data);
    return OPAL_ASYNC_CANCELLED;
}

static void failure_order(_Bool forward) {
    OpalChannelPair stream;
    opal_std_channel_create(&stream, 1, 0);
    supply(stream.sender, "bad");
    retired = 0;
    OpalAsyncTask *task = opal_async_new(sizeof(Producer), report_stop);
    ((Producer *)opal_async_frame(task))->sender = stream.sender;
    opal_async_set_cold_drop(task, retire_producer);
    opal_std_stream_bind(stream.receiver, task);
    OpalAsyncTask *consumer = body_failure(stream.receiver, forward);
    opal_rc_dec(stream.receiver);
    opal_async_run(consumer);
    OpalAsyncVoidResult *result = opal_async_take(consumer);
    assert(result->error && strstr(result->error, "invalid digit"));
    assert(error_suppressed_length(result->error) == 2);
    FsStringResult first = error_suppressed_at(result->error, 0);
    FsStringResult second = error_suppressed_at(result->error, 1);
    assert(!strcmp(first.value, "SourceCleanup"));
    assert(!strcmp(second.value, "InvalidDurationError"));
    opal_string_release(first.value);
    opal_string_release(second.value);
    opal_string_release((char *)result->error);
    opal_async_release(consumer);
    assert(retired == 1 && !opal_live_channels);
}

int __wrap_main(void) {
    failure_order(0);
    failure_order(1);
    exhaust_source(0);
    exhaust_source(1);
    for (int concurrent = 0; concurrent <= 1; ++concurrent) {
        producer_backed(1, concurrent);
        /* Ordinary blocked send, already-shielded send and a fresh send
         * issued by cleanup after the original send was cancelled. */
        for (shield_send = 0; shield_send <= 2; ++shield_send)
            producer_backed(0, concurrent);
    }
    discard_consumer();
    failed_pull(0);
    failed_pull(1);
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 2, 0);
    assert(!pair.error);
    supply(pair.sender, "Ada");
    supply(pair.sender, "Grace");
    opal_rc_dec(pair.sender);
    OpalAsyncTask *consumer = consume(pair.receiver);
    opal_rc_dec(pair.receiver);
    opal_async_run(consumer);
    assert(!((OpalAsyncVoidResult *)opal_async_take(consumer))->error);
    opal_async_release(consumer);
    opal_rc_release_module_roots();
    return 0;
}
