/* Supply a bounded stream to the generated public consumer without exposing
 * a fixture constructor in the standard library or ordinary runtime. */
#include <assert.h>
extern OpalAsyncTask *consume(OpalChannelOwner *);
extern OpalAsyncTask *first_only(OpalChannelOwner *);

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

int __wrap_main(void) {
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
