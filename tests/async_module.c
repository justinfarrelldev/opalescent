/* Build the same source as two independently unloadable callback providers
 * and a host. Use actual loader lifetime rather than mock refcounts. */
#define _GNU_SOURCE
#include <assert.h>
#include <stdint.h>
#include <string.h>

typedef struct {
    int turn;
    const char *text;
    void (*publish)(void *, void *);
} LiteralFrame;
typedef const char *ForeignArgument(void);
ForeignArgument foreign_argument;
#ifdef PROVIDER
int32_t resume_frame(void *frame) {
    int *turn = frame;
    return ++*turn == 1;
}
const char *foreign_argument(void) { return "cold input"; }
int32_t literal_result(void *frame) {
    LiteralFrame *child = frame;
    if (!child->turn++) return 1;
    child->text = "static child text";
    child->publish(frame, &child->text);
    return 0;
}
void drop_prefix(void *frame) { **(int **)frame += 1; }
#else
#include <dlfcn.h>
#include "../runtime/opal_rc.h"
#include "../runtime/opal_async.c"
#include "../runtime/opal_channel_owner.h"

char *opal_string_alloc(uint64_t size);
char *opal_string_capture(char *text);
char *opal_string_move_to_heap(char *text);
void *opal_rc_capture_provider(void *code);
void opal_string_release(char *value);
void opal_string_drop_child(char *, void ***, size_t *, size_t *);

typedef struct { int pc; OpalWeakRef *weak; char *text; } Promotion;
static int32_t promote(void *data) {
    Promotion *frame = data;
    if (!frame->pc++) {
        frame->text = opal_weak_upgrade_string(frame->weak);
        opal_weak_dec(frame->weak);
        frame->weak = NULL;
        return OPAL_ASYNC_YIELD;
    }
    assert(!strcmp(frame->text, "cold input"));
    opal_async_publish(frame, &frame->text);
    return OPAL_ASYNC_DONE;
}

static int32_t receive_promotion(void *data) {
    OpalAsyncTask *child = *(OpalAsyncTask **)data;
    if (child->state == OPAL_COLD) {
        opal_async_wait(data, child);
        return OPAL_ASYNC_WAIT;
    }
    char *text = *(char **)opal_async_take(child);
    opal_async_release(child);
    assert(!strcmp(text, "cold input"));
    opal_string_release(text);
    return OPAL_ASYNC_DONE;
}

typedef struct { int pc; const char *(*call)(char *); char *value; } Captured;
static const char *render(char *value) { return value; }
static int32_t render_later(void *data) {
    Captured *closure = data;
    if (!closure->pc++) return OPAL_ASYNC_YIELD;
    assert(!strcmp(closure->call(closure->value), "cold input"));
    opal_string_release(closure->value);
    return OPAL_ASYNC_DONE;
}

static int loaded(const char *name) {
    void *module = dlopen(name, RTLD_NOLOAD | RTLD_NOW);
    if (module) dlclose(module);
    return module != NULL;
}

typedef struct { int first; OpalAsyncResume callback; int result; } Consumer;
static int32_t invoke(void *data) {
    Consumer *consumer = data;
    if (!consumer->first++) return OPAL_ASYNC_YIELD;
    return consumer->callback(&consumer->result);
}

typedef struct {
    OpalAsyncTask *child;
    const char *provider, *observed;
    int turn;
    OpalAsyncResume make_result;
} LiteralParent;

static void next_literal(LiteralParent *body) {
    body->child = opal_async_new(sizeof(LiteralFrame), body->make_result);
    LiteralFrame *input = opal_async_frame(body->child);
    input->publish = opal_async_publish;
}

static int32_t consume_literal(void *frame) {
    LiteralParent *parent = frame;
    if (!parent->turn++) {
        opal_async_wait(frame, parent->child);
        return OPAL_ASYNC_WAIT;
    }
    if (parent->child) {
        parent->observed = *(const char **)opal_async_take(parent->child);
        opal_async_release(parent->child);
        parent->child = NULL;
        /* One old version, not one pin per result. */
        OpalAsyncProvider *pins = opal_async_owner(frame)->providers;
        assert(pins && !pins->next);
        if (parent->turn < 100) {
            next_literal(parent);
            opal_async_wait(frame, parent->child);
            return OPAL_ASYNC_WAIT;
        }
        return OPAL_ASYNC_YIELD;
    }
    assert(loaded(parent->provider));
    assert(!strcmp(parent->observed, "static child text"));
    return OPAL_ASYNC_DONE;
}

/* A queued literal can outlive both the producer task and its image's
 * original loader reference. Its drop visitor lives in a different image. */
static OpalChannelOwner *queued_literal(const char *path) {
    void *library = dlopen(path, RTLD_NOW);
    assert(library);
    ForeignArgument *literal = dlsym(library, "foreign_argument");
    assert(literal);
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 1, 0);
    assert(!pair.error);
    char *padded = opal_string_alloc(1024);
    assert(padded);
    strcpy(padded, "hi");
    OpalAsyncTask *cold = opal_std_channel_offer_string(pair.sender, padded);
    OpalChannelWait *pending = opal_async_frame(cold);
    assert(pending->packet && pending->packet->charge == 1024 + sizeof(padded));
    opal_async_drop_cold(cold);
    OpalAsyncTask *send = opal_std_channel_offer_string(pair.sender, (char *)literal());
    dlclose(library);
    assert(loaded(path));
    OpalAsyncQueue queue = {0};
    opal_async_schedule(&queue, send);
    opal_async_drain(&queue);
    assert(!((OpalAsyncVoidResult *)opal_async_take(send))->error);
    opal_async_release(send);
    opal_rc_dec(pair.sender);
    assert(loaded(path));
    return pair.receiver;
}

static void own_word(void *slot) {
    char **word = slot;
    *word = opal_string_move_to_heap(*word);
}

static void discard_literal(void *packet) { opal_string_release(*(char **)packet); }

static void drop_words(void *array, void ***stack, size_t *count, size_t *capacity) {
    char **words = opal_array_data(array, _Alignof(char *));
    for (size_t i = 0; i < opal_array_len(array); ++i)
        opal_string_drop_child(words[i], stack, count, capacity);
}

/* All's observing task is not a lifetime owner for a queued array. Unload
 * the provider before inspecting any bytes through the receiving endpoint. */
static void collected_literal(const char *path) {
    size_t baseline = opal_runtime_live_heap_bytes();
    void *library = dlopen(path, RTLD_NOW);
    assert(library);
    LiteralParent parent = {.make_result = dlsym(library, "literal_result")};
    assert(parent.make_result);
    next_literal(&parent);
    OpalAsyncTask *batch = opal_std_async_choose(1, OPAL_BATCH_ALL, sizeof(void *), sizeof(void *), 0, 0);
    opal_std_async_all_layout(batch, sizeof(char *), _Alignof(char *), 0, drop_words, own_word);
    opal_async_batch_push(batch, parent.child, discard_literal, 0);
    dlclose(library);
    assert(loaded(path));
    opal_async_run(batch);
    void *array = *(void **)opal_async_take(batch);
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 1, 0);
    assert(!pair.error);
    const size_t layout[] = {0, OPAL_FIELD_TEXT_ARRAY};
    OpalAsyncTask *send = opal_std_channel_product(pair.sender, &array, sizeof(array), layout, 1);
    opal_async_run(send);
    assert(!((OpalAsyncVoidResult *)opal_async_take(send))->error);
    opal_async_release(send);
    opal_rc_dec(pair.sender);
    opal_async_release(batch);
    assert(!loaded(path));
    OpalChannelPacket *packet = NULL;
    assert(opal_channel_pop(pair.receiver->endpoint, &packet) == OPAL_CHANNEL_OK);
    void *received = *(void **)opal_std_channel_payload(packet);
    char **words = opal_array_data(received, _Alignof(char *));
    assert(opal_array_len(received) == 1 && opal_string_capacity(words[0]) > 0);
    /* A surviving share prevents early retirement. Probing the array must
     * enumerate the child without consuming either reference. */
    opal_rc_inc(words[0]);
    assert(!opal_rc_can_end_lifetime(received));
    opal_string_release(words[0]);
    assert(opal_string_capacity(words[0]) > 0);
    assert(!strcmp(words[0], "static child text"));
    opal_std_channel_dispose(packet);
    opal_rc_dec(pair.receiver);
    assert(opal_runtime_live_heap_bytes() == baseline);
}

static void channel_literal(const char *path) {
    OpalChannelOwner *receiver = queued_literal(path);
    OpalChannelPacket *message = NULL;
    assert(opal_channel_pop(receiver->endpoint, &message) == OPAL_CHANNEL_OK);
    assert(!strcmp(*(char **)opal_std_channel_payload(message), "cold input"));
    opal_std_channel_dispose(message);
    assert(!loaded(path));
    opal_rc_dec(receiver);
}

typedef struct { OpalChannelOwner *receiver; OpalAsyncTask *pull; char *item; int pc; } Iterate;
static int32_t pull_literal(void *data) {
    Iterate *frame = data;
    if (frame->pc == 1) {
        frame->pc = 2;
        assert(opal_std_channel_take_item(frame->pull, &frame->item, sizeof(frame->item)));
        return OPAL_ASYNC_YIELD;
    }
    if (frame->pc == 3) {
        assert(!opal_std_channel_take_item(frame->pull, &frame->item, sizeof(frame->item)));
        assert(!strcmp(frame->item, "cold input"));
        opal_string_release(frame->item);
        return OPAL_ASYNC_DONE;
    }
    ++frame->pc;
    frame->pull = opal_std_channel_pull(frame->receiver);
    opal_async_wait(data, frame->pull);
    return OPAL_ASYNC_WAIT;
}

static void receive_literal(const char *path) {
    OpalChannelOwner *receiver = queued_literal(path);
    OpalAsyncTask *reader = opal_async_new(sizeof(Iterate), pull_literal);
    ((Iterate *)opal_async_frame(reader))->receiver = receiver;
    opal_async_run(reader);
    opal_rc_dec(receiver);
    assert(loaded(path));
    opal_async_release(reader);
    assert(!loaded(path));
}

static void reply_literal(const char *path) {
    void *library = dlopen(path, RTLD_NOW);
    assert(library);
    ForeignArgument *literal = dlsym(library, "foreign_argument");
    assert(literal);
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 1, 1);
    assert(!pair.error);
    assert(!opal_std_channel_answer_string(pair.sender, (char *)literal()));
    opal_rc_dec(pair.sender);
    dlclose(library);
    assert(loaded(path));
    OpalAsyncTask *receive = opal_std_channel_response(pair.receiver, sizeof(char *), sizeof(char *));
    opal_rc_dec(pair.receiver);
    opal_async_run(receive);
    OpalAsyncVoidResult *result = opal_async_take(receive);
    assert(loaded(path) && !result->error && !strcmp(result->value, "cold input"));
    opal_string_release(result->value);
    opal_async_release(receive);
    assert(!loaded(path));
}

/* String leaves can come from unrelated providers and include managed
 * shares. The inline scalar forces padding before the second leaf. */
typedef struct { char *left; int8_t tag; char *right; char *owned; } Words;
typedef struct { Words words; const char *error; } WordsResult;
static void product_literals(const char *a, const char *b, int reply) {
    void *first = dlopen(a, RTLD_NOW), *second = dlopen(b, RTLD_NOW);
    assert(first && second);
    ForeignArgument *left = dlsym(first, "foreign_argument"), *right = dlsym(second, "foreign_argument");
    assert(left && right);
    Words words = { (char *)left(), -1, (char *)right(), opal_string_alloc(1024) };
    assert(words.owned);
    strcpy(words.owned, "answer");
    size_t offsets[] = {offsetof(Words, left), OPAL_FIELD_TEXT, offsetof(Words, right), OPAL_FIELD_TEXT,
                        offsetof(Words, owned), OPAL_FIELD_TEXT};
    OpalChannelPair pair;
    opal_std_channel_create(&pair, 1, reply);
    assert(!pair.error);
    OpalAsyncTask *send = opal_std_channel_product(pair.sender, &words, sizeof(words), offsets, 3);
    dlclose(first);
    dlclose(second);
    assert(loaded(a) && loaded(b));
    if (reply) {
        assert(!send);
        OpalAsyncTask *read = opal_std_channel_response(pair.receiver, sizeof(Words), offsetof(WordsResult, error));
        opal_async_run(read);
        WordsResult *out = opal_async_take(read);
        assert(loaded(a) && loaded(b) && !out->error && out->words.tag == -1);
        assert(!strcmp(out->words.left, "cold input") && !strcmp(out->words.right, "cold input"));
        assert(!strcmp(out->words.owned, "answer"));
        opal_string_release(out->words.owned);
        opal_async_release(read);
    } else {
        OpalChannelWait *wait = opal_async_frame(send);
        assert(wait->packet->charge >= sizeof(words) + 1024);
        opal_async_drop_cold(send);
    }
    opal_rc_dec(pair.sender);
    opal_rc_dec(pair.receiver);
    assert(!loaded(a) && !loaded(b));
}

static void channel_provider(const char *path) {
    void *library = dlopen(path, RTLD_NOW);
    assert(library);
    void (*drop)(void *) = dlsym(library, "drop_prefix");
    assert(drop);
    OpalChannelEndpoint *tx, *rx;
    assert(opal_std_channel_open(1, 64, &tx, &rx));
    int drops = 0;
    OpalChannelPacket *packet = opal_std_channel_packet(sizeof(int *), 0, drop);
    *(int **)opal_std_channel_payload(packet) = &drops;
    assert(opal_channel_push(tx, &packet) == OPAL_CHANNEL_OK && !packet);
    opal_std_channel_release(tx);
    dlclose(library);
    assert(loaded(path) && !drops);
    opal_std_channel_release(rx);
    assert(!loaded(path) && drops == 1);
}

int main(int argc, char **argv) {
    assert(argc == 3);
    channel_provider(argv[2]);
    collected_literal(argv[1]);
    channel_literal(argv[1]);
    receive_literal(argv[1]);
    reply_literal(argv[1]);
    product_literals(argv[1], argv[2], 0);
    product_literals(argv[1], argv[2], 1);
    void *code = dlopen(argv[1], RTLD_NOW);
    void *cleanup = dlopen(argv[2], RTLD_NOW);
    assert(code && cleanup);
    OpalAsyncResume resume = dlsym(code, "resume_frame");
    void (*drop)(void *) = dlsym(cleanup, "drop_prefix");
    assert(resume && drop);
    OpalAsyncTask *pending = opal_async_new(sizeof(int), resume);
    OpalAsyncTask *cold = opal_async_new(sizeof(int *), resume);
    int count = 0;
    *(int **)opal_async_frame(cold) = &count;
    opal_async_set_cold_drop(cold, drop);
    dlclose(code);
    dlclose(cleanup);
    assert(loaded(argv[1]) && loaded(argv[2]));
    opal_async_drop_cold(cold);
    assert(count == 1 && !loaded(argv[2]) && loaded(argv[1]));
    opal_async_run_virtual(pending);
    assert(*(int *)opal_async_frame(pending) == 2 && loaded(argv[1]));
    opal_async_release(pending);
    assert(!loaded(argv[1]));

    /* The resumer belongs to the main executable. The captured function
     * belongs to another module and is used only after the first yield. */
    code = dlopen(argv[1], RTLD_NOW);
    assert(code);
    OpalAsyncTask *caller = opal_async_new(sizeof(Consumer), invoke);
    Consumer *consumer = opal_async_frame(caller);
    consumer->callback = dlsym(code, "resume_frame");
    assert(consumer->callback);
    opal_async_pin_callable(caller, (void *)consumer->callback);
    dlclose(code);
    assert(loaded(argv[1]));
    opal_async_run_virtual(caller);
    assert(consumer->result == 2 && loaded(argv[1]));
    opal_async_release(caller);
    assert(!loaded(argv[1]));

    code = dlopen(argv[1], RTLD_NOW);
    assert(code);
    ForeignArgument *literal = dlsym(code, "foreign_argument");
    assert(literal);
    OpalAsyncTask *input = opal_async_yield_now();
    const char *text = literal();
    opal_async_pin_string(input, text);
    opal_async_pin_string(input, "permanent");
    opal_async_pin_string(input, argv[0]);
    dlclose(code);
    assert(loaded(argv[1]));
    opal_async_run_virtual(input);
    assert(!strcmp(text, "cold input"));
    opal_async_release(input);
    assert(!loaded(argv[1]));

    code = dlopen(argv[1], RTLD_NOW);
    assert(code);
    literal = dlsym(code, "foreign_argument");
    assert(literal);
    /* The escaping closure has not constructed a task yet. Its private
     * provider owner protects the callback, not just the factory thunk. */
    void *token = opal_rc_capture_provider((void *)literal);
    char *words[] = {opal_string_move_to_heap((char *)literal())};
    dlclose(code);
    assert(loaded(argv[1]));
    assert(!strcmp(literal(), "cold input"));
    opal_rc_dec(token);
    assert(!loaded(argv[1]));
    assert(!strcmp(words[0], "cold input"));
    assert(opal_string_move_to_heap(words[0]) == words[0]);
    opal_string_release(words[0]);

    code = dlopen(argv[1], RTLD_NOW);
    assert(code);
    literal = dlsym(code, "foreign_argument");
    assert(literal);
    /* Non-image borrowed strings have their own caller-managed lifetime. */
    OpalWeakRef *external = opal_weak_alloc_static_string(argv[0]);
    assert(opal_weak_upgrade(external) == argv[0]);
    opal_weak_dec(external);
    OpalAsyncTask *deferred = opal_async_new(sizeof(Captured), render_later);
    Captured *closure = opal_async_frame(deferred);
    closure->call = render;
    closure->value = opal_string_capture((char *)literal());
    OpalWeakRef *weak = opal_weak_alloc_static_string(literal());
    dlclose(code);
    assert(loaded(argv[1]));
    assert(!strcmp(opal_weak_upgrade(weak), "cold input"));
    OpalAsyncTask *promotion = opal_async_new(sizeof(Promotion), promote);
    ((Promotion *)opal_async_frame(promotion))->weak = weak;
    OpalAsyncTask *observer = opal_async_new(sizeof(promotion), receive_promotion);
    *(OpalAsyncTask **)opal_async_frame(observer) = promotion;
    opal_async_run_virtual(observer);
    opal_async_release(observer);
    assert(!loaded(argv[1]));
    opal_async_run_virtual(deferred);
    opal_async_release(deferred);

    code = dlopen(argv[1], RTLD_NOW);
    assert(code);
    OpalAsyncTask *parent = opal_async_new(sizeof(LiteralParent), consume_literal);
    LiteralParent *body = opal_async_frame(parent);
    body->provider = argv[1];
    body->make_result = dlsym(code, "literal_result");
    assert(body->make_result);
    next_literal(body);
    dlclose(code);
    opal_async_run_virtual(parent);
    opal_async_release(parent);
    assert(!loaded(argv[1]));
}
#endif
