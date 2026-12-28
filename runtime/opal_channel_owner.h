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

/* Borrowed after evaluating the await operand, when any moves have already
 * cleared their slots. Neither the task nor the endpoint is retained. */
void opal_std_channel_wait_owner(const OpalChannelOwner *owner) {
    if (!owner || !owner->endpoint || owner->endpoint->closed) return;
    if (!opal_current_task || owner->endpoint->sender) abort();
    OpalChannel *channel = owner->endpoint->channel;
    channel->receiver_task = opal_current_task->diagnostic_id;
    channel->receiver_turn = opal_current_task->last_turn;
}

/* A direct snapshot samples live slots immediately before capture. This is
 * a single-use observation, not evidence for a subsequent wait cycle. */
void opal_std_channel_snapshot_owner(const OpalChannelOwner *owner) {
    if (!opal_current_task || !owner || !owner->endpoint || owner->endpoint->closed) return;
    if (owner->endpoint->sender) abort();
    OpalChannel *channel = owner->endpoint->channel;
    channel->snapshot_epoch = opal_channel_snapshot_epoch;
    channel->snapshot_holder = opal_current_task->diagnostic_id;
}

/* A reusable closure can inspect the original endpoint's closed state,
 * but it cannot delay lexical producer retirement. Its wrapper owns only
 * a transport reference, never the open-producer authority. */
static void opal_channel_view_drop(void *data, void ***stack, size_t *count, size_t *capacity) {
    (void)stack; (void)count; (void)capacity;
    OpalChannelOwner *view = data;
    opal_std_channel_release(view->endpoint);
}

OpalChannelOwner *opal_std_channel_capture_sender(OpalChannelOwner *owner) {
    OpalChannelEndpoint *sender = owner->endpoint;
    if (!sender || !sender->sender || sender->channel->reply) abort();
    OpalChannelOwner *view = opal_rc_alloc(sizeof(*view), opal_channel_view_drop);
    if (!view) abort();
    opal_std_channel_retain(sender);
    view->endpoint = sender;
    return view;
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

/* Move the lexical receiver, not a second producer/consumer capability.
 * The cold group now owes the close, including on abandonment. */
OpalAsyncTask *opal_std_channel_each(OpalChannelOwner *owner, int32_t limit,
        void *callback, OpalEachFactory make, void (*drop)(void *),
        void (*dispose)(void *), int32_t checked) {
    OpalChannelEndpoint *receiver = owner->endpoint;
    owner->endpoint = NULL;
    opal_rc_dec(owner);
    return opal_std_each(receiver, limit, callback, make, drop, dispose, checked);
}

void opal_std_channel_seal_admission(OpalChannelOwner *owner) {
    opal_std_channel_seal(owner->endpoint);
}

void opal_std_channel_finish(OpalChannelOwner *owner) {
    /* Deferred close retains this wrapper, not a second close authority.
     * An admitted or discarded group already took the endpoint with it. */
    if (owner->endpoint) opal_std_channel_close(owner->endpoint);
}

static OpalAsyncTask *opal_channel_rejected(OpalChannelEndpoint *sender, int oversized) {
    OpalAsyncTask *task = opal_channel_operation(sender, NULL);
    OpalChannelWait *wait = opal_async_frame(task);
    wait->status = oversized ? OPAL_CHANNEL_OVERSIZE : OPAL_CHANNEL_ALLOCATION_FAILED;
    return task;
}

/* The generated caller transfers exactly one initialized share. No wait or
 * checkpoint intervenes between copying that share and publishing the cold
 * frame. Reject oversized inputs before allocating packet storage. Even a
 * failed reservation returns a cold checked outcome, not a synchronous throw. */
OpalAsyncTask *opal_std_channel_offer(OpalChannelOwner *owner, void *value,
                                      size_t size, size_t retained, void (*drop)(void *)) {
    OpalChannelEndpoint *sender = owner->endpoint;
    if (!sender->sender || sender->channel->reply) abort();
    size_t limit = sender->channel->byte_limit;
    int oversized = size > limit || retained > limit;
    OpalChannelPacket *packet = oversized ? NULL : opal_std_channel_packet(size, retained, drop);
    if (packet) {
        if (size) memcpy(packet->payload, value, size);
        return opal_std_channel_send(sender, packet);
    }
    OpalAsyncTask *task = opal_channel_rejected(sender, oversized);
    if (drop) drop(value);
    return task;
}

size_t opal_string_capacity(const char *value);
void opal_string_release(char *value);

/* Compiler layout table: pairs of target words (byte offset, kind). */
enum { OPAL_FIELD_TEXT, OPAL_FIELD_REPLY, OPAL_FIELD_FLAT_RC, OPAL_FIELD_TEXT_ARRAY };

/* Charge capacity once and only inspect initialized elements. Aggregate
 * stores materialize literal text; the array visitor owns all these shares.
 * Stop before transferring anything to a packet or publishing a reply. */
static size_t opal_channel_array_charge(const void *array, size_t kind, size_t remaining, int *stopped) {
    size_t bytes = opal_std_rc_allocation_size(array);
    if (kind == OPAL_FIELD_FLAT_RC || bytes > remaining) return bytes;
    size_t length = opal_array_len(array);
    if (!length) return bytes;
    const unsigned char *items = opal_array_data_const(array, _Alignof(void *));
    for (size_t i = 0; i < length; ++i) {
        if (!(i % 32) && opal_async_helper_poll()) {
            *stopped = 1;
            return 0;
        }
        void *item;
        memcpy(&item, items + i * sizeof(item), sizeof(item));
        /* One level per static array dimension, never per element. Rank one
         * has tags 2 (scalar) and 3 (text); higher ranks add two per layer. */
        size_t capacity = kind == OPAL_FIELD_TEXT_ARRAY ? opal_string_capacity(item) :
            opal_channel_array_charge(item, kind - 2, remaining - bytes, stopped);
        if (*stopped) return 0;
        if (capacity > remaining - bytes) return SIZE_MAX;
        bytes += capacity;
    }
    return bytes;
}

static void *opal_channel_leaf_at(void *value, size_t offset) {
    void *pointer;
    memcpy(&pointer, (unsigned char *)value + offset, sizeof(pointer));
    return pointer;
}

static size_t opal_channel_reply_charge(OpalChannelOwner *answer) {
    if (!answer->endpoint || !answer->endpoint->sender || !answer->endpoint->channel->reply) abort();
    return sizeof(*answer) + sizeof(*answer->endpoint) + sizeof(OpalChannel);
}

/* Bit 31 identifies a relative target-word offset. Positive rank denotes
 * array dimensions, stride, alignment and a counted layout. Rank zero is
 * one record pointer. Offset zero is reserved for a Bytes leaf. */
#define OPAL_FIELD_SEQUENCE ((size_t)1 << 31)
#define OPAL_FIELD_BYTES OPAL_FIELD_SEQUENCE

/* Plain Bytes store their octets in the RC allocation. A shared view
 * retains an additional allocation, conservatively charged per share. */
static size_t opal_channel_bytes_charge(const void *value) {
    size_t bytes = opal_std_rc_allocation_size(value);
#ifdef OPAL_WORK_DOMAINS
    size_t backing = opal_shared_backing_size(value);
    if (backing > SIZE_MAX - bytes) return SIZE_MAX;
    bytes += backing;
#endif
    return bytes;
}
static size_t opal_channel_member_charge(void *fields, size_t extent, const size_t *layout,
        size_t count, size_t remaining, int *stopped);

/* Each element selects its own case. Never touch another variant's fields:
 * even the extent of the allocation depends on the active case. */
static size_t opal_channel_nominal_charge(void *record, const size_t *layout,
        size_t remaining, int *stopped) {
    size_t bytes = opal_std_rc_allocation_size(record);
    if (bytes > remaining) return SIZE_MAX;
    size_t extent = opal_std_rc_payload_size(record);
    size_t cases = layout[1];
    const size_t *body = layout + 2;
    if (cases) {
        uint64_t tag;
        if (extent < sizeof(tag)) abort();
        memcpy(&tag, record, sizeof(tag));
        for (size_t i = 0; ; ++i) {
            if (i == cases) abort();
            if (i && !(i % 32) && opal_async_helper_poll()) {
                *stopped = 1;
                return 0;
            }
            uint64_t candidate = (uint64_t)body[0] | ((uint64_t)body[1] << 32);
            size_t length = body[2];
            body += 3;
            if (candidate == tag) break;
            body += length;
        }
    }
    size_t fields = opal_channel_member_charge(record, extent, body + 1, body[0],
        remaining - bytes, stopped);
    if (*stopped) return 0;
    return fields > remaining - bytes ? SIZE_MAX : bytes + fields;
}

static size_t opal_channel_sequence_charge(void *array, const size_t *sequence,
        size_t rank, size_t remaining, int *stopped) {
    size_t bytes = opal_std_rc_allocation_size(array);
    if (bytes > remaining) return SIZE_MAX;
    size_t length = opal_array_len(array);
    if (!length) return bytes;
    if (!rank) abort();
    size_t stride = rank > 1 ? sizeof(void *) : sequence[1];
    if (!stride) abort();
    size_t align = rank > 1 ? _Alignof(void *) : sequence[2];
    unsigned char *items = opal_array_data(array, align);
    size_t offset = (size_t)(items - (unsigned char *)array);
    size_t extent = opal_std_rc_payload_size(array);
    if (offset > extent || length > (extent - offset) / stride) abort();
    for (size_t i = 0; i < length; ++i) {
        if (!(i % 32) && opal_async_helper_poll()) {
            *stopped = 1;
            return 0;
        }
        void *item = items + i * stride;
        size_t charge;
        if (rank > 1) {
            charge = opal_channel_sequence_charge(opal_channel_leaf_at(item, 0), sequence,
                rank - 1, remaining - bytes, stopped);
        } else {
            charge = opal_channel_member_charge(item, stride, sequence + 4, sequence[3],
                remaining - bytes, stopped);
        }
        if (*stopped) return 0;
        if (charge > remaining - bytes) return SIZE_MAX;
        bytes += charge;
    }
    return bytes;
}

static size_t opal_channel_member_charge(void *fields, size_t extent, const size_t *layout,
        size_t count, size_t remaining, int *stopped) {
    if (count > extent / sizeof(void *)) abort();
    size_t charge = 0;
    for (size_t i = 0; i < count; ++i) {
        size_t offset = layout[2*i], kind = layout[2*i + 1];
        if (offset > extent - sizeof(void *)) abort();
        void *pointer = opal_channel_leaf_at(fields, offset);
        size_t bytes;
        if (kind == OPAL_FIELD_BYTES) bytes = opal_channel_bytes_charge(pointer);
        else if (kind & OPAL_FIELD_SEQUENCE) {
            const size_t *sequence = layout + (kind ^ OPAL_FIELD_SEQUENCE);
            bytes = sequence[0] ?
                opal_channel_sequence_charge(pointer, sequence, sequence[0], remaining - charge, stopped) :
                opal_channel_nominal_charge(pointer, sequence, remaining - charge, stopped);
        } else if (kind == OPAL_FIELD_TEXT) bytes = opal_string_capacity(pointer);
        else if (kind == OPAL_FIELD_REPLY) bytes = opal_channel_reply_charge(pointer);
        else bytes = opal_channel_array_charge(pointer, kind, remaining - charge, stopped);
        if (*stopped) return 0;
        if (bytes > remaining - charge) return SIZE_MAX;
        charge += bytes;
    }
    return charge;
}

static void opal_channel_drop_leaf(void *value, size_t offset, size_t kind) {
    void *pointer = opal_channel_leaf_at(value, offset);
    if (kind == OPAL_FIELD_TEXT) opal_string_release(pointer);
    else opal_rc_dec(pointer); /* Reply wrapper, Bytes or one array/record root. */
}

static void opal_channel_drop_product(void *value) {
    OpalChannelPacket *packet = (OpalChannelPacket *)((unsigned char *)value - offsetof(OpalChannelPacket, payload));
    for (size_t i = packet->leaf_count; i; --i)
        opal_channel_drop_leaf(value, packet->leaves[i-1].offset, packet->leaves[i-1].kind);
}

/* Offsets describe the statically bounded managed leaves of an inline
 * product. No caller-owned layout pointer survives this call. Count every
 * retained share conservatively, even if two fields alias the same text. */
static void *opal_channel_product(OpalChannelOwner *owner, void *value, size_t size,
                                  const size_t *offsets, size_t count, int record) {
    OpalChannelEndpoint *sender = owner->endpoint;
    if (!sender->sender || (record && size != sizeof(void *))) abort();
    void *fields = record ? opal_channel_leaf_at(value, 0) : value;
    size_t extent = record ? opal_std_rc_payload_size(fields) : size;
    if (count > extent / sizeof(void *)) abort();
    int reply = sender->channel->reply;
    if (reply) sender = opal_std_channel_move(owner);
    int closed = reply && sender->channel->receiver_closed;
    size_t limit = sender->channel->byte_limit;
    size_t owners = record ? 1 : count;
    int oversized = size > limit || owners > (limit - size) / sizeof(OpalChannelLeaf);
    size_t charge = oversized ? 0 : size + owners * sizeof(OpalChannelLeaf);
    if (record) {
        size_t allocation = opal_std_rc_allocation_size(fields);
        if (allocation > limit - charge) oversized = 1;
        else charge += allocation;
    }
    int stopped = 0;
    if (!closed && !oversized) {
        size_t bytes = opal_channel_member_charge(fields, extent, offsets, count, limit - charge, &stopped);
        if (bytes > limit - charge) oversized = 1;
        else charge += bytes;
    }
    /* Record construction materializes strings and pins its drop visitor.
     * On every path retire the root once, never its borrowed children. */
    const size_t root[] = {0, OPAL_FIELD_FLAT_RC};
    if (record) {
        offsets = root;
        count = 1;
    }
    OpalChannelPacket *packet = closed || oversized || stopped ? NULL :
        opal_std_channel_packet(size, charge, opal_channel_drop_product);
    if (packet && count) {
        packet->leaves = malloc(count * sizeof(OpalChannelLeaf));
        if (!packet->leaves) {
            opal_std_channel_dispose(packet); /* no initialized leaves yet */
            packet = NULL;
        }
    }
    if (!packet) {
        for (size_t i = count; i; --i) opal_channel_drop_leaf(value, offsets[2*i-2], offsets[2*i-1]);
        if (stopped) {
            if (reply) opal_std_channel_release(sender);
            return NULL;
        }
        if (reply) {
            opal_std_channel_release(sender);
            return closed ? "ReceiverClosedError" : "AllocationFailureError";
        }
        return opal_channel_rejected(sender, oversized);
    }
    if (size) memcpy(packet->payload, value, size);
    for (size_t i = 0; i < count; ++i) {
        size_t offset = offsets[2*i], kind = offsets[2*i + 1];
        void *module = NULL;
        if (kind == OPAL_FIELD_TEXT) {
            char *text = opal_channel_leaf_at(value, offset);
            if (!opal_string_capacity(text)) module = opal_pin_string_image(text);
        }
        packet->leaves[i] = (OpalChannelLeaf){offset, kind, module};
    }
    packet->leaf_count = count;
    if (reply) return (void *)opal_std_send_reply(sender, packet);
    return opal_std_channel_send(sender, packet);
}

void *opal_std_channel_product(OpalChannelOwner *owner, void *value, size_t size,
                               const size_t *offsets, size_t count) {
    return opal_channel_product(owner, value, size, offsets, count, 0);
}

void *opal_std_channel_record(OpalChannelOwner *owner, void *value, size_t size,
                              const size_t *offsets, size_t count) {
    return opal_channel_product(owner, value, size, offsets, count, 1);
}

/* A queued request owns the only reply producer. If never dispatched,
 * releasing that wrapper closes the one-shot sender and wakes its peer. */
static void opal_channel_drop_reply_sender(void *value) {
    OpalChannelOwner *answer;
    memcpy(&answer, value, sizeof(answer));
    opal_rc_dec(answer);
}

OpalAsyncTask *opal_std_channel_offer_request(OpalChannelOwner *owner, OpalChannelOwner *answer) {
    size_t charge = sizeof(answer) + opal_channel_reply_charge(answer);
    return opal_std_channel_offer(owner, &answer, sizeof(answer), charge, opal_channel_drop_reply_sender);
}

static void opal_channel_drop_string(void *slot) {
    opal_string_release(*(char **)slot);
}

/* Charge the entire retained allocation, not just the visible prefix. A
 * static literal has no heap allocation but needs its own image reference. */
OpalAsyncTask *opal_std_channel_offer_string(OpalChannelOwner *owner, char *text) {
    size_t bytes = opal_string_capacity(text);
    size_t retained = bytes > SIZE_MAX - sizeof(text) ? SIZE_MAX : bytes + sizeof(text);
    OpalAsyncTask *task = opal_std_channel_offer(owner, &text, sizeof(text), retained,
                                                opal_channel_drop_string);
    OpalChannelWait *wait = opal_async_frame(task);
    if (wait->packet && !bytes) wait->packet->data_module = opal_pin_string_image(text);
    return task;
}

OpalAsyncTask *opal_std_channel_pull(OpalChannelOwner *receiver) {
    return opal_std_channel_next(receiver->endpoint);
}

/* Only reached after the child cancellation check. On EOF leave the
 * destination untouched. Otherwise transfer the full initialized value and
 * any provider needed after the pull frame and queue have both retired. */
static int32_t opal_channel_take_item(OpalAsyncTask *pull, void *destination, size_t size, char **failure) {
    OpalAsyncVoidResult *result = opal_async_take(pull);
    if (result->error || !opal_current_task) abort();
    OpalChannelPacket *packet = result->value;
    result->value = NULL;
    opal_async_release(pull);
    if (!packet) return 0;
    if (packet->pull_error) {
        if (!failure) abort();
        opal_channel_unpack(packet, failure, sizeof(*failure));
        return 0;
    }
    opal_channel_unpack(packet, destination, size);
    return 1;
}

int32_t opal_std_channel_take_item(OpalAsyncTask *pull, void *destination, size_t size) {
    return opal_channel_take_item(pull, destination, size, NULL);
}

/* Provider ABI: the producer owns the sender and reports errors in source
 * order via offer_error. Its own completion is void. Ordinary channels never
 * acquire a join right over independent callers of send. */
void opal_std_stream_bind(OpalChannelOwner *receiver, OpalAsyncTask *producer) {
    OpalChannelEndpoint *endpoint = receiver->endpoint;
    if (!endpoint || endpoint->closed || endpoint->sender || endpoint->channel->reply ||
        endpoint->producer || !producer || producer->state != OPAL_COLD || producer->owner) abort();
    endpoint->producer = producer;
}

OpalAsyncTask *opal_std_stream_begin(OpalChannelOwner *receiver) {
    OpalAsyncTask *producer = opal_channel_take_producer(receiver->endpoint);
    if (producer) {
        producer->stream_producer = OPAL_STREAM_ACTIVE;
        producer->stream_source = receiver->endpoint->channel;
        opal_async_start(producer);
    }
    return producer;
}

/* Only the successful, empty pull edge proves exhaustion. A break, stopped
 * pull or failure still needs cancellation, even if the sender has closed. */
void opal_std_stream_exhausted(OpalAsyncTask *producer) {
    if (!producer) return;
    if (producer->stream_producer != OPAL_STREAM_ACTIVE || producer->owner != opal_current_task) abort();
    producer->stream_producer = OPAL_STREAM_EOF;
}

/* Join the existing child, not a second child that waits on its sibling.
 * The lexical receiver remains live throughout the shielded join. */
OpalAsyncTask *opal_std_stream_end(OpalAsyncTask *producer) {
    if (!producer) return opal_async_yield_now();
    int exhausted = producer->stream_producer == OPAL_STREAM_EOF;
    if ((!exhausted && producer->stream_producer != OPAL_STREAM_ACTIVE) ||
        producer->owner != opal_current_task || !opal_current_task->shield_depth) abort();
    producer->stream_producer = OPAL_STREAM_JOINING;
    if (!exhausted || opal_current_task->stop_requested) {
        /* Disarm ordinary sends first. Shielded sends cannot be cancelled,
         * but must not wait for space after the last pull. Keep all queued
         * values and the receiver alive until the producer has joined. */
        opal_async_request_stop(producer);
        opal_channel_seal_admission(producer->stream_source);
    }
    producer->stream_source = NULL;
    return producer;
}

void *opal_std_stream_joined(OpalAsyncTask *producer) {
    opal_async_dispose(producer);
    return NULL;
}

/* A failed pull occupies one normal bounded slot in source order. The
 * consumer propagates it before publishing a new iteration binding. */
OpalAsyncTask *opal_std_stream_offer_error(OpalChannelOwner *source, char *error) {
    if (!error) abort();
    OpalAsyncTask *task = opal_std_channel_offer_string(source, error);
    OpalChannelWait *wait = opal_async_frame(task);
    if (wait->packet) wait->packet->pull_error = 1;
    return task;
}

int32_t opal_std_stream_take_item(OpalAsyncTask *pull, void *destination, size_t size, char **failure) {
    *failure = NULL;
    return opal_channel_take_item(pull, destination, size, failure);
}

/* Return the target's checked packet directly so timeout, start and batch
 * observations all use the same typed result visitor as an ordinary await. */
OpalAsyncTask *opal_std_channel_response(OpalChannelOwner *owner, size_t size, uint64_t offset) {
    OpalChannelEndpoint *receiver = opal_std_channel_move(owner);
    if (receiver->sender || offset < size || offset > SIZE_MAX - sizeof(void *)) abort();
    OpalAsyncTask *task = opal_channel_frame(receiver, NULL, (size_t)offset + sizeof(void *));
    OpalChannelWait *wait = opal_async_frame(task);
    wait->typed_response = 1;
    wait->response_size = size;
    wait->response_error = (size_t)offset;
    task->stop_before_dispatch = opal_reply_stop;
    return task;
}

/* The sole sender is consumed even on allocation failure. Dropping it then
 * wakes the waiting receiver with ReplyMissingError, never an empty slot. */
static const char *opal_channel_answer(OpalChannelOwner *owner, void *value, size_t size,
                                       void (*drop)(void *), void *data_module) {
    OpalChannelEndpoint *sender = opal_std_channel_move(owner);
    if (!sender->sender) abort();
    int closed = sender->channel->receiver_closed;
    OpalChannelPacket *packet = closed ? NULL : opal_std_channel_packet(size, size, drop);
    if (!packet) {
        opal_std_channel_release(sender);
        if (drop) drop(value);
        opal_unpin_address(data_module);
        return closed ? "ReceiverClosedError" : "AllocationFailureError";
    }
    if (size) memcpy(packet->payload, value, size);
    packet->data_module = data_module;
    return opal_std_send_reply(sender, packet);
}

const char *opal_std_channel_answer(OpalChannelOwner *owner, void *value, size_t size,
                                    void (*drop)(void *)) {
    return opal_channel_answer(owner, value, size, drop, NULL);
}

const char *opal_std_channel_answer_string(OpalChannelOwner *owner, char *text) {
    void *module = opal_string_capacity(text) ? NULL : opal_pin_string_image(text);
    return opal_channel_answer(owner, &text, sizeof(text), opal_channel_drop_string, module);
}

OpalChannelOwner *opal_std_channel_clone(OpalChannelOwner *owner) {
    return opal_channel_wrap(opal_std_channel_clone_sender(owner->endpoint));
}

/* A closed sender cannot create another open producer, even while some
 * other sender keeps the queue live. Publish the error and owner together. */
const char *opal_std_channel_copy_sender(OpalChannelOwner *source, OpalChannelOwner **out) {
    *out = NULL;
    if (source->endpoint->closed) return "SenderClosedError";
    *out = opal_std_channel_clone(source);
    return *out ? NULL : "AllocationFailureError";
}

/* Use explicit result storage on all targets. Never publish a half-pair. */
void opal_std_channel_create_bounded(OpalChannelPair *out, int32_t capacity, int32_t reply, int32_t bytes) {
    *out = (OpalChannelPair){ .error = "AllocationFailureError" };
    if (!reply && (capacity <= 0 || bytes <= 0)) {
        out->error = "InvalidChannelCapacityError";
        return;
    }
    OpalChannelEndpoint *tx, *rx;
    if (reply ? !opal_std_reply_open(&tx, &rx) : !opal_std_channel_open(capacity, (size_t)bytes, &tx, &rx)) return;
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

void opal_std_channel_create(OpalChannelPair *out, int32_t capacity, int32_t reply) {
    opal_std_channel_create_bounded(out, capacity, reply, 8 * 1024 * 1024);
}
#endif
