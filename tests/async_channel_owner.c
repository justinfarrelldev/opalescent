/* A Perceus share must not create another open sender. The final lexical
 * release closes once, even if a cold operation still holds the endpoint. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async.c"
#include "../runtime/opal_rc.h"
#include "../runtime/opal_channel_owner.h"

static int fail_after;
void *__real_opal_rc_alloc(size_t, void (*)(void *, void ***, size_t *, size_t *));
void *__wrap_opal_rc_alloc(size_t bytes, void (*drop)(void *, void ***, size_t *, size_t *)) {
    if (fail_after && !--fail_after) return NULL;
    return __real_opal_rc_alloc(bytes, drop);
}

int main(void) {
    OpalChannelPair pair;
    for (int reply = 0; reply <= 1; ++reply) {
        for (int i = 1; i <= 2; ++i) {
            fail_after = i;
            opal_std_channel_create(&pair, 1, reply);
            assert(!fail_after && !pair.sender && !pair.receiver && !strcmp(pair.error, "AllocationFailureError"));
        }
    }
    opal_std_channel_create(&pair, 0, 0);
    assert(!pair.sender && !pair.receiver && !strcmp(pair.error, "InvalidChannelCapacityError"));
    opal_std_channel_create(&pair, 1, 0);
    assert(pair.sender && pair.receiver && !pair.error);
    OpalChannelEndpoint *tx = pair.sender->endpoint;
    OpalChannel *channel = pair.receiver->endpoint->channel;
    opal_rc_inc(pair.sender);
    assert(channel->senders == 1);
    OpalChannelOwner *copy = opal_std_channel_clone(pair.sender);
    assert(copy && channel->senders == 2);
    opal_rc_dec(pair.sender);
    assert(!tx->closed);
    OpalAsyncTask *pending = opal_std_channel_send(tx, opal_std_channel_packet(1, 1, NULL));
    opal_rc_dec(pair.sender);
    assert(tx->closed && channel->senders == 1);
    opal_async_drop_cold(pending);
    opal_std_channel_finish(copy);
    assert(channel->senders == 0);
    opal_rc_dec(copy);
    opal_rc_dec(pair.receiver);

    opal_std_channel_create(&pair, 1, 1);
    assert(!pair.error);
    OpalChannelEndpoint *reply = opal_std_channel_move(pair.sender);
    opal_rc_dec(pair.sender);
    assert(!reply->closed);
    opal_rc_dec(pair.receiver);
    const char *error = opal_std_send_reply(reply, opal_std_channel_packet(1, 1, NULL));
    assert(error && !strcmp(error, "ReceiverClosedError"));
    return 0;
}
