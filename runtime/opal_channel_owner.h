/* Perceus owns the lexical capability, not the transport's in-flight
 * reference. Retains for a borrow, a defer or a capture must never extend
 * the number of open producers. Only clone_sender creates a new one. */
#ifndef OPAL_CHANNEL_OWNER_H
#define OPAL_CHANNEL_OWNER_H

typedef struct { OpalChannelEndpoint *endpoint; } OpalChannelOwner;
typedef struct { OpalChannelOwner *sender, *receiver; const char *error; } OpalChannelPair;

static void opal_channel_owner_drop(void *data, void ***stack, size_t *count, size_t *capacity) {
    (void)stack; (void)count; (void)capacity;
    OpalChannelOwner *owner = data;
    if (!owner->endpoint) return;
    opal_std_channel_close(owner->endpoint);
    opal_std_channel_release(owner->endpoint);
}

/* Adopt exactly one transport share, rolling it back on allocation failure. */
static OpalChannelOwner *opal_channel_wrap(OpalChannelEndpoint *endpoint) {
    if (!endpoint) return NULL;
    OpalChannelOwner *owner = opal_rc_alloc(sizeof(*owner), opal_channel_owner_drop);
    if (owner) owner->endpoint = endpoint;
    else opal_std_channel_release(endpoint);
    return owner;
}

/* A one-shot send or receive claims the endpoint before the source slot is
 * retired. A later drop of the empty owner cannot close the moved endpoint. */
OpalChannelEndpoint *opal_std_channel_move(OpalChannelOwner *owner) {
    OpalChannelEndpoint *endpoint = owner->endpoint;
    if (!endpoint || !endpoint->channel->reply) abort();
    owner->endpoint = NULL;
    return endpoint;
}

void opal_std_channel_finish(OpalChannelOwner *owner) {
    opal_std_channel_close(owner->endpoint);
}

OpalChannelOwner *opal_std_channel_clone(OpalChannelOwner *owner) {
    return opal_channel_wrap(opal_std_channel_clone_sender(owner->endpoint));
}

/* Use explicit result storage on all targets. Never publish a half-pair. */
void opal_std_channel_create(OpalChannelPair *out, int32_t capacity, int32_t reply) {
    *out = (OpalChannelPair){ .error = "AllocationFailureError" };
    if (!reply && capacity <= 0) {
        out->error = "InvalidChannelCapacityError";
        return;
    }
    OpalChannelEndpoint *tx, *rx;
    const size_t default_bytes = 8u * 1024u * 1024u;
    if (reply ? !opal_std_reply_open(&tx, &rx) : !opal_std_channel_open(capacity, default_bytes, &tx, &rx)) return;
    OpalChannelOwner *sender = opal_channel_wrap(tx);
    if (!sender) {
        opal_std_channel_release(rx);
        return;
    }
    OpalChannelOwner *receiver = opal_channel_wrap(rx);
    if (!receiver) {
        opal_rc_dec(sender);
        return;
    }
    *out = (OpalChannelPair){ .sender = sender, .receiver = receiver };
}
#endif
