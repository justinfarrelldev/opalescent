/* Local channel storage. All transitions run on the owning executor. No
 * queue link retains a task, and a slot owns exactly one initialized packet.
 * Intrusive storage makes even a large configured capacity cheap when idle. */
#ifndef OPAL_ASYNC_CHANNEL_H
#define OPAL_ASYNC_CHANNEL_H

typedef enum {
    OPAL_CHANNEL_OK, OPAL_CHANNEL_PENDING, OPAL_CHANNEL_END,
    OPAL_CHANNEL_CLOSED, OPAL_CHANNEL_OVERSIZE, OPAL_CHANNEL_ALLOCATION_FAILED
} OpalChannelStatus;

/* Composite leaves keep their own data images, independently of the
 * destructor's code image. Offsets are relative to the inline payload. */
typedef struct {
    size_t offset, kind;
    void *module;
} OpalChannelLeaf;

typedef struct OpalChannelPacket {
    struct OpalChannelPacket *next;
    size_t size, charge;
    void (*drop)(void *);
    void *module, *data_module;
    OpalChannelLeaf *leaves;
    size_t leaf_count;
    int pull_error;
    max_align_t payload[];
} OpalChannelPacket;

typedef struct OpalChannelWait OpalChannelWait;
typedef struct OpalChannel {
    struct OpalChannel *older, *newer;
    uint64_t creator;
    OpalChannelWait *first, *last, *reader;
    int pumping;
    OpalChannelPacket *head, *tail;
    size_t count, capacity, bytes, byte_limit;
    uint64_t diagnostic_id;
    /* The receiver is unique. This observation expires on resumption, even
     * if the endpoint is later moved into an as-yet unstarted frame. */
    uint64_t receiver_task, receiver_turn;
    uint64_t snapshot_epoch, snapshot_holder;
    size_t endpoints, senders;
    int receiver_closed, reply, sealed;
} OpalChannel;

/* Non-owning, executor-local inventory. A channel can predate a drive or
 * survive it, so never install a pointer into a stack-allocated queue. */
static OPAL_THREAD_LOCAL OpalChannel *opal_live_channels;
static OPAL_THREAD_LOCAL uint64_t opal_channel_snapshot_epoch = 1;

typedef struct {
    OpalChannel *channel;
    size_t shares;
    OpalChannelWait *first, *last; /* Same-endpoint FIFO for bounded close. */
    OpalAsyncTask *producer; /* Cold until the consuming iterator takes it. */
    int sender, closed;
} OpalChannelEndpoint;

/* The iterator or dispatcher takes the sole activation and join right.
 * Clearing this field removes the endpoint's cold-drop obligation. */
static inline OpalAsyncTask *opal_channel_take_producer(OpalChannelEndpoint *endpoint) {
    OpalAsyncTask *task = endpoint->producer;
    endpoint->producer = NULL;
    return task;
}

/* Reserve before moving any input. The caller computes retained payload
 * bytes including indirect buffers; fixed inline storage is always charged.
 * Initializing the payload and handing it to its first owner cannot park. */
OpalChannelPacket *opal_std_channel_packet(size_t size, size_t retained, void (*drop)(void *)) {
    if (size > SIZE_MAX - sizeof(OpalChannelPacket)) return NULL;
    OpalChannelPacket *packet = malloc(sizeof(*packet) + size);
    if (!packet) return NULL;
    packet->next = NULL;
    packet->size = size;
    packet->charge = retained < size ? size : retained;
    packet->drop = drop;
    packet->module = opal_pin_address((uintptr_t)drop);
    packet->data_module = NULL;
    packet->leaves = NULL;
    packet->leaf_count = 0;
    packet->pull_error = 0;
    return packet;
}

void *opal_std_channel_payload(OpalChannelPacket *packet) { return packet->payload; }

void opal_std_channel_dispose(OpalChannelPacket *packet) {
    if (packet->drop) packet->drop(packet->payload);
    for (size_t i = 0; i < packet->leaf_count; ++i) opal_unpin_address(packet->leaves[i].module);
    free(packet->leaves);
    opal_unpin_address(packet->data_module);
    opal_unpin_address(packet->module);
    free(packet);
}

static OpalChannelEndpoint *opal_channel_endpoint(OpalChannel *channel, int sender) {
    if (channel->endpoints == SIZE_MAX) return NULL;
    OpalChannelEndpoint *endpoint = malloc(sizeof(*endpoint));
    if (!endpoint) return NULL;
    *endpoint = (OpalChannelEndpoint){ .channel = channel, .shares = 1, .sender = sender };
    ++channel->endpoints;
    if (sender) ++channel->senders;
    return endpoint;
}

/* Publish both endpoints together, never a partially constructed channel. */
int32_t opal_std_channel_open(int32_t capacity, size_t byte_limit,
                              OpalChannelEndpoint **sender, OpalChannelEndpoint **receiver) {
    if (capacity <= 0 || !byte_limit) return 0;
    OpalChannel *channel = calloc(1, sizeof(*channel));
    if (!channel) return 0;
    static OPAL_THREAD_LOCAL uint64_t channel_serial;
    channel->diagnostic_id = ++channel_serial;
    channel->capacity = (size_t)capacity;
    channel->byte_limit = byte_limit;
    OpalChannelEndpoint *tx = opal_channel_endpoint(channel, 1);
    OpalChannelEndpoint *rx = opal_channel_endpoint(channel, 0);
    if (!tx || !rx) {
        free(tx);
        free(rx);
        free(channel);
        return 0;
    }
    channel->creator = opal_current_task ? opal_current_task->diagnostic_id : 0;
    channel->older = opal_live_channels;
    if (channel->older) channel->older->newer = channel;
    opal_live_channels = channel;
    *sender = tx;
    *receiver = rx;
    return 1;
}

OpalChannelEndpoint *opal_std_channel_clone_sender(OpalChannelEndpoint *sender) {
    if (!sender->sender || sender->closed || sender->channel->reply) return NULL;
    return opal_channel_endpoint(sender->channel, 1);
}

/* A deferred close or an in-flight call keeps the same capability alive,
 * not a second open producer that can delay end-of-stream. */
void opal_std_channel_retain(OpalChannelEndpoint *endpoint) {
    if (!endpoint->shares || endpoint->shares == SIZE_MAX) abort();
    ++endpoint->shares;
}

static void opal_channel_progress(OpalChannel *);
static void opal_channel_progress_endpoint(OpalChannelEndpoint *);

/* Classify the FIFO head without committing it. A registered writer behind
 * a just-woken peer need not still be waiting for receiver capacity. */
static inline OpalChannelStatus opal_channel_admission(const OpalChannelEndpoint *sender,
                                                       const OpalChannelPacket *packet) {
    const OpalChannel *channel = sender->channel;
    if (!sender->sender || !packet || packet->next) abort();
    if (sender->closed || channel->receiver_closed || channel->sealed) return OPAL_CHANNEL_CLOSED;
    if (packet->charge > channel->byte_limit) return OPAL_CHANNEL_OVERSIZE;
    if (channel->count == channel->capacity || packet->charge > channel->byte_limit - channel->bytes)
        return OPAL_CHANNEL_PENDING;
    return OPAL_CHANNEL_OK;
}

/* A pending or rejected send still owns its original packet. Only a
 * successful commit clears the source, before any receiver can run. */
static inline OpalChannelStatus opal_channel_push(OpalChannelEndpoint *sender, OpalChannelPacket **source) {
    OpalChannel *channel = sender->channel;
    OpalChannelPacket *packet = *source;
    OpalChannelStatus admission = opal_channel_admission(sender, packet);
    if (admission != OPAL_CHANNEL_OK) return admission;
    *source = NULL;
    if (channel->tail) channel->tail->next = packet;
    else channel->head = packet;
    channel->tail = packet;
    ++channel->count;
    channel->bytes += packet->charge;
    opal_channel_progress(channel);
    return OPAL_CHANNEL_OK;
}

static inline OpalChannelStatus opal_channel_pop(OpalChannelEndpoint *receiver, OpalChannelPacket **out) {
    OpalChannel *channel = receiver->channel;
    if (receiver->sender || *out) abort();
    /* Closing discards unread items. The ordinary stream is now exhausted;
     * ReceiverClosedError belongs to the producer, not an infallible pull. */
    if (receiver->closed) return channel->reply ? OPAL_CHANNEL_CLOSED : OPAL_CHANNEL_END;
    OpalChannelPacket *packet = channel->head;
    if (!packet) return channel->senders && !channel->sealed ? OPAL_CHANNEL_PENDING : OPAL_CHANNEL_END;
    channel->head = packet->next;
    if (!channel->head) channel->tail = NULL;
    packet->next = NULL;
    --channel->count;
    channel->bytes -= packet->charge;
    *out = packet;
    opal_channel_progress(channel);
    return OPAL_CHANNEL_OK;
}

/* Linearize at the same executor-local boundary as push. Preserve queued
 * packets for the owner; each rejected writer wakes the next on its turn. */
static void opal_channel_seal_admission(OpalChannel *channel) {
    if (channel->reply) abort();
    if (channel->sealed) return;
    channel->sealed = 1;
    opal_channel_progress(channel);
}

void opal_std_channel_seal(OpalChannelEndpoint *sender) {
    if (!sender->sender) abort();
    opal_channel_seal_admission(sender->channel);
}

void opal_std_channel_close(OpalChannelEndpoint *endpoint) {
    if (endpoint->closed) return;
    endpoint->closed = 1;
    OpalChannel *channel = endpoint->channel;
    if (endpoint->sender) {
        --channel->senders;
        opal_channel_progress_endpoint(endpoint);
        return;
    }
    /* Detach the whole queue before a payload destructor can close a
     * nested reply sender. No destructor observes partially drained state. */
    channel->receiver_closed = 1;
    if (endpoint->producer) {
        opal_async_drop_cold(opal_channel_take_producer(endpoint));
    }
    OpalChannelPacket *packet = channel->head;
    channel->head = channel->tail = NULL;
    channel->count = channel->bytes = 0;
    opal_channel_progress_endpoint(endpoint);
    while (packet) {
        OpalChannelPacket *next = packet->next;
        opal_std_channel_dispose(packet);
        packet = next;
    }
}

void opal_std_channel_release(OpalChannelEndpoint *endpoint) {
    if (!endpoint->shares) abort();
    if (--endpoint->shares) return;
    opal_std_channel_close(endpoint);
    OpalChannel *channel = endpoint->channel;
    if (!--channel->endpoints) {
        if (channel->newer) channel->newer->older = channel->older;
        else opal_live_channels = channel->older;
        if (channel->older) channel->older->newer = channel->newer;
        free(channel);
    }
    free(endpoint);
}
#endif
