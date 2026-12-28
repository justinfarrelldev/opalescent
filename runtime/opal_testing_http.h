/* Included only in the isolated native worker runtime. One process owns one
 * attempt; the virtual scheduler owns all dispatch and cancellation state. */
enum { OPAL_HTTP_SCRIPT_ENTRIES = 16 };
typedef struct OpalHttpScript {
    char uri[OPAL_HTTP_URI + 1];
    unsigned char *body;
    size_t length;
    int32_t status, delay_ms;
} OpalHttpScript;

static OpalHttpScript opal_http_scripts[OPAL_HTTP_SCRIPT_ENTRIES];
static size_t opal_http_script_count, opal_http_script_next;
static int opal_http_script_locked;
static int64_t opal_http_script_attempts, opal_http_script_pending;
static const char *opal_http_script_failure;

static void opal_testing_http_fail(const char *failure) {
    if (!opal_http_script_failure) opal_http_script_failure = failure;
}

static void opal_testing_http_add(const char *uri, int32_t status, const char *body, int32_t delay_ms) {
    if (opal_http_script_locked) {
        opal_testing_http_fail("HTTP script configured after request construction");
        return;
    }
    size_t uri_length = strnlen(uri, OPAL_HTTP_URI + 1);
    size_t length = body ? strnlen(body, OPAL_HTTP_BODY + 1) : 0;
    if (uri_length > OPAL_HTTP_URI || !opal_http_uri_scheme(uri) ||
        (body && (status < 200 || status > 599)) || length > OPAL_HTTP_BODY ||
        delay_ms < 0 || opal_http_script_count == OPAL_HTTP_SCRIPT_ENTRIES) {
        opal_testing_http_fail("invalid scripted HTTP expectation");
        return;
    }
    unsigned char *bytes = length ? malloc(length) : NULL;
    if (length && !bytes) {
        opal_testing_http_fail("could not copy scripted HTTP response");
        return;
    }
    if (length) memcpy(bytes, body, length);
    OpalHttpScript *entry = &opal_http_scripts[opal_http_script_count++];
    *entry = (OpalHttpScript){.body = bytes, .length = length, .status = status, .delay_ms = delay_ms};
    memcpy(entry->uri, uri, uri_length + 1);
}

void script_http_get(const char *uri, int32_t status, const char *body, int32_t delay_ms) {
    opal_testing_http_add(uri, status, body, delay_ms);
}

void script_http_failure(const char *uri, int32_t delay_ms) {
    opal_testing_http_add(uri, 0, NULL, delay_ms);
}

int64_t http_attempts(void) { return opal_http_script_attempts; }
int64_t pending_http_requests(void) { return opal_http_script_pending; }

static OpalHttpScript *opal_testing_http_dispatch(const OpalHttpPacket *packet, int buffered) {
    ++opal_http_script_attempts;
    if (!opal_http_script_count) return NULL;
    if (opal_http_script_next == opal_http_script_count) {
        opal_testing_http_fail("extra scripted HTTP request");
        return NULL;
    }
    OpalHttpScript *entry = &opal_http_scripts[opal_http_script_next];
    if (!buffered || packet->method != OPAL_HTTP_GET || strcmp(packet->uri, entry->uri)) {
        opal_testing_http_fail("unexpected scripted HTTP request; expected the next exact buffered GET URI");
        return NULL;
    }
    ++opal_http_script_next;
    return entry;
}

static void opal_testing_http_complete(OpalHttpExchange *exchange, OpalHttpScript *entry) {
    OpalHttpPacket *packet = exchange->packet;
    if (!entry || !entry->status) exchange->error = "HttpConnectionError";
    else if (entry->length > packet->body_limit) exchange->error = "HttpResponseSizeError";
    else {
        packet->status = entry->status;
        packet->body = entry->body;
        packet->body_length = entry->length;
        entry->body = NULL;
        exchange->poll.result.value = opal_http_adopt(packet);
        if (!exchange->poll.result.value) exchange->error = "AllocationFailureError";
    }
}

static void opal_testing_http_retire(OpalHttpExchange *exchange) {
    exchange->script = NULL;
    --opal_http_script_pending;
    opal_async_owner(exchange)->notify_worker_stop = NULL;
}

/* The scheduler cancels a parked timer without resuming its frame. Retire
 * the exchange before that wait ticket is disarmed. */
static void opal_testing_http_stop(void *data) {
    opal_testing_http_retire(data);
    opal_http_drop(data);
}

static int opal_testing_http_ready(OpalHttpExchange *exchange, int stop) {
    OpalHttpScript *entry = exchange->script;
    if (entry) opal_testing_http_retire(exchange);
    else {
        if (stop || exchange->error) return 1;
        if (!opal_http_uri_scheme(exchange->packet->uri)) {
            exchange->error = "InvalidUriError";
            return 1;
        }
        entry = opal_testing_http_dispatch(exchange->packet, 1);
        if (entry && entry->delay_ms) {
            exchange->script = entry;
            ++opal_http_script_pending;
            exchange->poll.duration = entry->delay_ms;
            opal_current_task->notify_worker_stop = opal_testing_http_stop;
            return 0;
        }
    }
    if (!stop) opal_testing_http_complete(exchange, entry);
    return 1;
}

int opal_testing_http_has_script(void) {
    return opal_http_script_count != 0 || opal_http_script_failure != NULL;
}

/* This runs only after the test's lifecycle drained children and cleanup. */
const char *opal_testing_http_verify(void) {
    const char *failure = opal_http_script_failure;
    if (!failure && opal_http_script_pending) failure = "scripted HTTP request still pending";
    if (!failure && opal_http_script_next != opal_http_script_count)
        failure = "unmet scripted HTTP expectation";
    for (size_t i = 0; i < opal_http_script_count; ++i) free(opal_http_scripts[i].body);
    return failure;
}
