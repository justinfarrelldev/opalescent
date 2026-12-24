/* Supply a bounded stream to the generated public consumer without exposing
 * a fixture constructor in the standard library or ordinary runtime. */
#include <assert.h>
extern OpalAsyncTask *consume(OpalChannelOwner *);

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

int __wrap_main(void) {
    discard_consumer();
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
