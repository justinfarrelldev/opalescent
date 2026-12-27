/* A Perceus share must not create another open sender. The final lexical
 * release closes once, even if a cold operation still holds the endpoint. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async.c"
#include "../runtime/opal_rc.h"
static int poll_count, stop_at;
static int charge_poll(void) {
    if (stop_at && ++poll_count == stop_at) return 1;
    return opal_async_helper_poll();
}
#define opal_async_helper_poll charge_poll
#include "../runtime/opal_channel_owner.h"
#undef opal_async_helper_poll

static int fail_after;
void *__real_opal_rc_alloc(size_t, void (*)(void *, void ***, size_t *, size_t *));
void *__wrap_opal_rc_alloc(size_t bytes, void (*drop)(void *, void ***, size_t *, size_t *)) {
    if (fail_after && !--fail_after) return NULL;
    return __real_opal_rc_alloc(bytes, drop);
}

static int packet_failure, drops;
static size_t product_failure;
void *__real_malloc(size_t);
void *__wrap_malloc(size_t bytes) {
    if (product_failure && product_failure == bytes) {
        product_failure = 0;
        return NULL;
    }
    if (packet_failure && bytes == sizeof(OpalChannelPacket) + sizeof(int32_t)) {
        packet_failure = 0;
        return NULL;
    }
    return __real_malloc(bytes);
}

static void drop_message(void *data) {
    assert(*(int32_t *)data == 42);
    ++drops;
}

static void construct_send(void) {
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 1, 0);
    assert(!pair.error);
    int32_t message = 42;
    for (int attempt = 0; attempt < 4; ++attempt) {
        packet_failure = attempt == 1;
        size_t charge = attempt == 2 ? SIZE_MAX : 80;
        OpalAsyncTask *task = opal_std_channel_offer(pair.sender, &message, sizeof(message), charge, drop_message);
        assert(!packet_failure && !pair.sender->endpoint->channel->count);
        if (!attempt) {
            opal_async_drop_cold(task);
            assert(drops == 1);
            continue;
        }
        OpalAsyncQueue queue = {0};
        opal_async_schedule(&queue, task);
        opal_async_drain(&queue);
        OpalAsyncVoidResult *result = opal_async_take(task);
        if (attempt == 3) {
            assert(!result->error && pair.sender->endpoint->channel->bytes == charge && drops == 3);
        } else {
            assert(result->error && !strcmp(result->error, attempt == 1 ? "AllocationFailureError" : "ChannelMessageTooLargeError"));
            assert(drops == attempt + 1);
        }
        opal_async_release(task);
    }
    opal_rc_dec(pair.sender);
    opal_rc_dec(pair.receiver);
    assert(drops == 4);
}

typedef struct { int32_t number; const char *error; } CheckedReply;
static void typed_reply(void) {
    for (int attempt = 0; attempt < 4; ++attempt) {
        OpalChannelPair pair;
        opal_std_channel_create(&pair, 1, 1);
        assert(!pair.error);
        OpalAsyncTask *receive = opal_std_channel_response(pair.receiver, sizeof(int32_t), offsetof(CheckedReply, error));
        opal_rc_dec(pair.receiver);
        if (attempt == 3) opal_async_drop_cold(receive);
        int32_t value = 42;
        int prior = drops;
        if (attempt != 1) {
            packet_failure = attempt == 2;
            const char *error = opal_std_channel_answer(pair.sender, &value, sizeof(value), drop_message);
            if (!attempt) assert(!error);
            else assert(error && !strcmp(error, attempt == 2 ? "AllocationFailureError" : "ReceiverClosedError"));
            assert(!packet_failure && !pair.sender->endpoint);
        }
        opal_rc_dec(pair.sender);
        if (attempt != 3) {
            opal_async_run(receive);
            CheckedReply *reply = opal_async_take(receive);
            if (attempt) assert(reply->error && !strcmp(reply->error, "ReplyMissingError"));
            else {
                assert(!reply->error && reply->number == 42 && prior == drops);
                drop_message(&reply->number);
            }
            opal_async_release(receive);
        }
        assert(drops == prior + (attempt != 1));
    }
}

/* The runtime registry itself can keep a leaked allocation reachable.
 * Require one release for each distinct field, not merely a clean LSan exit. */
static char *live_fields[2];
void __real_opal_string_release(char *text);
void __wrap_opal_string_release(char *text) {
    if (text && text == live_fields[0]) live_fields[0] = NULL;
    else if (text && text == live_fields[1]) live_fields[1] = NULL;
    else abort();
    __real_opal_string_release(text);
}

extern char *opal_string_alloc(uint64_t size);
static void product_rollback(void) {
    for (int attempt = 0; attempt < 3; ++attempt) {
        OpalChannelPair pair;
        opal_std_channel_create(&pair, 1, 0);
        assert(!pair.error);
        char *words[] = {opal_string_alloc(64), opal_string_alloc(128)};
        assert(words[0] && words[1] && words[0] != words[1]);
        memcpy(live_fields, words, sizeof(words));
        size_t offsets[] = {0, OPAL_FIELD_TEXT, sizeof(char *), OPAL_FIELD_TEXT};
        if (!attempt) product_failure = sizeof(OpalChannelPacket) + sizeof(words);
        if (attempt == 1) product_failure = 2 * sizeof(OpalChannelLeaf);
        if (attempt == 2) pair.sender->endpoint->channel->byte_limit = 128;
        OpalAsyncTask *send = opal_std_channel_product(pair.sender, words, sizeof(words), offsets, 2);
        assert(!product_failure && !pair.sender->endpoint->channel->count);
        assert(!live_fields[0] && !live_fields[1]);
        opal_async_run(send);
        OpalAsyncVoidResult *result = opal_async_take(send);
        assert(result->error && !strcmp(result->error, attempt == 2 ? "ChannelMessageTooLargeError" : "AllocationFailureError"));
        opal_async_release(send);
        opal_rc_dec(pair.receiver);
        opal_rc_dec(pair.sender);
    }
}

/* A one-element logical prefix can retain a much larger backing store.
 * Every rollback retires its own share, including leaf-table failure. */
static void array_capacity(void) {
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 1, 0);
    assert(!pair.error);
    OpalChannel *channel = pair.sender->endpoint->channel;
    size_t baseline = opal_runtime_live_heap_bytes();
    const size_t layout[] = {0, OPAL_FIELD_FLAT_RC};
    for (int attempt = 0; attempt < 4; ++attempt) {
        void *array = opal_array_alloc(8, 8, 1, 1024, NULL);
        assert(array);
        size_t retained = opal_runtime_live_heap_bytes() - baseline;
        assert(retained >= 8192);
        channel->byte_limit = attempt == 1 ? 1024 : 16384;
        if (attempt == 2) product_failure = sizeof(OpalChannelLeaf);
        OpalAsyncTask *task = opal_std_channel_product(pair.sender, &array, sizeof(array), layout, 1);
        assert(!product_failure);
        if (!attempt) opal_async_drop_cold(task);
        else {
            opal_async_run(task);
            OpalAsyncVoidResult *result = opal_async_take(task);
            if (attempt == 3) {
                assert(!result->error && channel->bytes >= retained + sizeof(array) + sizeof(OpalChannelLeaf));
                opal_std_channel_finish(pair.receiver);
            } else {
                assert(result->error && !strcmp(result->error, attempt == 1 ? "ChannelMessageTooLargeError" : "AllocationFailureError"));
            }
            opal_async_release(task);
        }
        assert(opal_runtime_live_heap_bytes() == baseline);
    }
    opal_rc_dec(pair.sender);
    opal_rc_dec(pair.receiver);
}

/* Cancel inside a row after traversing the outer array. The caller keeps
 * a separate share; the transferred root must be retired exactly once. */
static void stop_in_row(const size_t *layout, size_t checkpoint) {
    for (int reply = 0; reply <= 1; ++reply) {
        size_t baseline = opal_runtime_live_heap_bytes();
        OpalChannelPair pair;
        opal_std_channel_create(&pair, 1, reply);
        void *row = opal_array_alloc(sizeof(char *), _Alignof(char *), 64, 64, NULL);
        void *matrix = opal_array_alloc(sizeof(void *), _Alignof(void *), 2, 2, NULL);
        assert(row && matrix && !pair.error);
        char **texts = opal_array_data(row, _Alignof(char *));
        for (size_t i = 0; i < 64; ++i) texts[i] = "literal";
        void **rows = opal_array_data(matrix, _Alignof(void *));
        rows[0] = rows[1] = row;
        opal_rc_inc(matrix);
        poll_count = 0;
        stop_at = checkpoint;
        void *result = opal_std_channel_product(pair.sender, &matrix, sizeof(matrix), layout, 1);
        assert(!result && poll_count == stop_at && opal_rc_is_unique(matrix));
        assert(!pair.receiver->endpoint->channel->count);
        assert((pair.sender->endpoint == NULL) == reply);
        stop_at = 0;
        opal_rc_dec(matrix);
        opal_rc_dec(row);
        opal_rc_dec(pair.sender);
        opal_rc_dec(pair.receiver);
        assert(opal_runtime_live_heap_bytes() == baseline);
    }
}

int main(void) {
    const size_t matrix[] = {0, OPAL_FIELD_TEXT_ARRAY + 2};
    stop_in_row(matrix, 2);
    /* Same pointer representation, now interpreted as two dimensions
     * of inline products with one text field. Stop at element 32. */
    const size_t products[] = {0, OPAL_FIELD_SEQUENCE | 2, 2, sizeof(char *),
        _Alignof(char *), 1, 0, OPAL_FIELD_TEXT};
    stop_in_row(products, 3);
    array_capacity();
    product_rollback();
    construct_send();
    typed_reply();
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
    OpalChannelOwner *copy = pair.sender;
    fail_after = 1;
    const char *failure = opal_std_channel_copy_sender(pair.sender, &copy);
    assert(failure && !strcmp(failure, "AllocationFailureError"));
    assert(!copy && !fail_after && channel->senders == 1 && channel->endpoints == 2);
    assert(!opal_std_channel_copy_sender(pair.sender, &copy));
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
