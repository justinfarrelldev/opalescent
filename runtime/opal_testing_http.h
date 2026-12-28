/* Included only in the isolated native worker runtime. One process owns one
 * attempt; the virtual scheduler owns all dispatch and cancellation state. */
enum { OPAL_HTTP_SCRIPT_ENTRIES = 16 };
typedef struct OpalHttpScript {
    char *uri;
    OpalHttpMethod method;
    OpalBytes request, headers, response;
    const char *error;
    int32_t status, delay_ms;
    int deny;
} OpalHttpScript;

static OpalHttpScript opal_http_scripts[OPAL_HTTP_SCRIPT_ENTRIES];
static size_t opal_http_script_count, opal_http_script_next;
static int opal_http_script_locked;
static int64_t opal_http_script_attempts, opal_http_script_pending;
static const char *opal_http_script_failure;

static void opal_testing_http_fail(const char *failure) {
    if (!opal_http_script_failure) opal_http_script_failure = failure;
}

static int opal_testing_http_method(const char *name) {
    static const char *const methods[] = {
        [OPAL_HTTP_GET] = "GET", [OPAL_HTTP_HEAD] = "HEAD", [OPAL_HTTP_OPTIONS] = "OPTIONS",
        [OPAL_HTTP_DELETE] = "DELETE", [OPAL_HTTP_POST] = "POST", [OPAL_HTTP_PUT] = "PUT",
        [OPAL_HTTP_PATCH] = "PATCH",
    };
    for (size_t i = 0; i < sizeof(methods) / sizeof(*methods); ++i)
        if (!strcmp(name, methods[i])) return (int)i;
    return -1;
}

static int opal_testing_http_copy(OpalBytes *target, const OpalBytes *source) {
    if (!source->length) return 1;
    uint8_t *data = malloc(source->length);
    if (!data) return 0;
    memcpy(data, source->data, source->length);
    *target = (OpalBytes){source->length, data};
    return 1;
}

static void opal_testing_http_free(OpalHttpScript *entry) {
    free(entry->uri);
    free(entry->request.data);
    free(entry->headers.data);
    free(entry->response.data);
}

static void opal_testing_http_add(const char *method, const char *uri, const OpalHttpScript *source) {
    if (opal_http_script_locked) {
        opal_testing_http_fail("HTTP script configured after request construction");
        return;
    }
    int verb = opal_testing_http_method(method);
    size_t length = strnlen(uri, OPAL_HTTP_URI + 1);
    if (verb < 0 || length > OPAL_HTTP_URI || !opal_http_uri_scheme(uri) ||
        (!source->error && (source->status < 200 || source->status > 599)) ||
        source->request.length > OPAL_HTTP_BODY || source->headers.length > OPAL_HTTP_HEADERS ||
        source->response.length > OPAL_HTTP_BODY || source->delay_ms < 0 ||
        opal_http_script_count == OPAL_HTTP_SCRIPT_ENTRIES) {
        opal_testing_http_fail("invalid scripted HTTP expectation");
        return;
    }
    OpalHttpScript entry = {.method = (OpalHttpMethod)verb, .uri = malloc(length + 1),
        .status = source->status, .delay_ms = source->delay_ms, .error = source->error, .deny = source->deny};
    if (!entry.uri || !opal_testing_http_copy(&entry.request, &source->request) ||
        !opal_testing_http_copy(&entry.headers, &source->headers) ||
        !opal_testing_http_copy(&entry.response, &source->response)) {
        opal_testing_http_free(&entry);
        opal_testing_http_fail("could not copy scripted HTTP expectation");
        return;
    }
    memcpy(entry.uri, uri, length + 1);
    opal_http_scripts[opal_http_script_count++] = entry;
}

void script_http_get(const char *uri, int32_t status, const char *body, int32_t delay_ms) {
    opal_testing_http_add("GET", uri, &(OpalHttpScript){.status = status, .delay_ms = delay_ms,
        .response = {strnlen(body, OPAL_HTTP_BODY + 1), (uint8_t *)body}});
}

void script_http_failure(const char *uri, int32_t delay_ms) {
    opal_testing_http_add("GET", uri, &(OpalHttpScript){.error = "HttpConnectionError", .delay_ms = delay_ms});
}

void script_http_response(const char *method, const char *uri, const OpalBytes *request,
    int32_t status, const OpalBytes *headers, const OpalBytes *response, int32_t delay_ms) {
    opal_testing_http_add(method, uri, &(OpalHttpScript){.request = *request, .status = status,
        .headers = *headers, .response = *response, .delay_ms = delay_ms});
}

void script_http_disconnect(const char *method, const char *uri, const OpalBytes *request, int32_t delay_ms) {
    opal_testing_http_add(method, uri, &(OpalHttpScript){.request = *request,
        .error = "HttpProtocolError", .delay_ms = delay_ms});
}

/* A deliberate probe consumes one exact denial; it never enables networking. */
void expect_http_denied(const char *method, const char *uri) {
    opal_testing_http_add(method, uri, &(OpalHttpScript){.error = "HttpConnectionError", .deny = 1});
}

_Bool http_headers_equal(const OpalBytes *actual, const OpalBytes *expected) {
    return opal_std_bytes_equals(actual, expected);
}

int64_t http_attempts(void) { return opal_http_script_attempts; }
int64_t pending_http_requests(void) { return opal_http_script_pending; }

static OpalHttpScript *opal_testing_http_dispatch(const OpalHttpPacket *packet, int buffered) {
    ++opal_http_script_attempts;
    if (!opal_http_script_count) {
        opal_testing_http_fail("unexpected HTTP request without a script");
        return NULL;
    }
    if (opal_http_script_next == opal_http_script_count) {
        opal_testing_http_fail("extra scripted HTTP request");
        return NULL;
    }
    OpalHttpScript *entry = &opal_http_scripts[opal_http_script_next];
    if (!buffered && !entry->deny) {
        opal_testing_http_fail("unexpected HTTP stream; replay only supports deliberate denial");
        return NULL;
    }
    if (packet->method != entry->method || strcmp(packet->uri, entry->uri)) {
        opal_testing_http_fail("unexpected scripted HTTP request; method or URI differs");
        return NULL;
    }
    OpalBytes upload = {packet->upload_length, packet->upload};
    if (!opal_std_bytes_equals(&entry->request, &upload)) {
        opal_testing_http_fail("unexpected scripted HTTP request; payload differs");
        return NULL;
    }
    ++opal_http_script_next;
    return entry;
}

static void opal_testing_http_complete(OpalHttpExchange *exchange, OpalHttpScript *entry) {
    OpalHttpPacket *packet = exchange->packet;
    if (!entry) exchange->error = "HttpConnectionError";
    else if (entry->error) exchange->error = entry->error;
    else if (entry->response.length > packet->body_limit) exchange->error = "HttpResponseSizeError";
    else {
        packet->status = entry->status;
        packet->headers = entry->headers.data;
        packet->header_length = entry->headers.length;
        packet->body = entry->response.data;
        packet->body_length = entry->response.length;
        entry->headers.data = entry->response.data = NULL;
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

static int32_t opal_testing_http_step(OpalHttpExchange *exchange, int stop) {
    OpalHttpScript *entry = exchange->script;
    if (entry) opal_testing_http_retire(exchange);
    else {
        if (stop || exchange->error) return OPAL_ASYNC_DONE;
        if (!opal_http_uri_scheme(exchange->packet->uri)) {
            exchange->error = "InvalidUriError";
            return OPAL_ASYNC_DONE;
        }
        /* Compare the same bounded, owned upload that would reach curl. */
        if (!opal_http_prepare(exchange)) return OPAL_ASYNC_YIELD;
        if (exchange->error) return OPAL_ASYNC_DONE;
        entry = opal_testing_http_dispatch(exchange->packet, 1);
        if (entry && entry->delay_ms) {
            exchange->script = entry;
            ++opal_http_script_pending;
            exchange->poll.duration = entry->delay_ms;
            opal_current_task->notify_worker_stop = opal_testing_http_stop;
            return OPAL_ASYNC_TIMER;
        }
    }
    if (!stop) opal_testing_http_complete(exchange, entry);
    return OPAL_ASYNC_DONE;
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
    for (size_t i = 0; i < opal_http_script_count; ++i) opal_testing_http_free(&opal_http_scripts[i]);
    return failure;
}
