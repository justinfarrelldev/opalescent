/* Buffered HTTP. The scheduler owns exchange frames and RC values. A worker
 * may see only its raw packet, never a task pointer, string or Bytes object. */
#if defined(__has_include)
# if __has_include(<curl/curl.h>)
#  include <curl/curl.h>
#  define OPAL_HAS_CURL 1
# endif
#endif

enum { OPAL_HTTP_URI = 8192, OPAL_HTTP_HEADERS = 32768,
       OPAL_HTTP_BODY = 1024 * 1024, OPAL_HTTP_WORKERS = 4 };

typedef struct {
    int32_t status;
    OpalBytes *headers, *body;
} OpalHttpResponse;

typedef struct {
    char *uri;
    unsigned char *headers, *body;
    size_t header_length, body_length, body_limit;
    long status;
    const char *error;
    int stopped, done;
} OpalHttpPacket;

typedef struct {
    OpalWorker worker;
    OpalHttpPacket *packet;
    int closing;
} OpalHttpLane;

typedef struct OpalHttpPool {
    OpalHttpLane lanes[OPAL_HTTP_WORKERS];
    size_t count;
} OpalHttpPool;

typedef struct {
    OpalAsyncTimer poll;
    OpalHttpPacket *packet;
    OpalHttpLane *lane;
    const char *error;
} OpalHttpExchange;

static void opal_http_drop(void *data) {
    OpalHttpExchange *exchange = data;
    OpalHttpPacket *packet = exchange->packet;
    if (!packet) return;
    free(packet->uri);
    free(packet->headers);
    free(packet->body);
    free(packet);
    exchange->packet = NULL;
}

static void opal_http_response_drop(void *data, void ***stack, size_t *top, size_t *cap) {
    OpalHttpResponse *response = data;
    opal_rc_drop_child(response->body, stack, top, cap);
    opal_rc_drop_child(response->headers, stack, top, cap);
}

static OpalBytes *opal_http_bytes(const unsigned char *data, size_t length) {
    OpalBytes *bytes = opal_rc_alloc_tracked(sizeof(*bytes) + length, NULL, OPAL_RC_DEBUG_COUNTER_BYTES);
    if (!bytes) return NULL;
    bytes->length = length;
    bytes->data = (uint8_t *)(bytes + 1);
    if (length) memcpy(bytes->data, data, length);
    return bytes;
}

static OpalHttpResponse *opal_http_adopt(OpalHttpPacket *packet) {
    OpalHttpResponse *response = opal_rc_alloc(sizeof(*response), opal_http_response_drop);
    if (!response) return NULL;
    response->status = (int32_t)packet->status;
    response->headers = opal_http_bytes(packet->headers, packet->header_length);
    response->body = opal_http_bytes(packet->body, packet->body_length);
    if (response->headers && response->body) return response;
    opal_rc_dec(response);
    return NULL;
}

#ifdef OPAL_HAS_CURL
/* Resolve the optional backend on the worker, not at process startup. The
 * library remains loaded: resolver threads can outlive an easy handle. */
typedef struct {
    CURL *(*init)(void);
    void (*cleanup)(CURL *);
    void (*reset)(CURL *);
    CURLcode (*set)(CURL *, CURLoption, ...);
    CURLcode (*info)(CURL *, CURLINFO, ...);
    CURLcode (*perform)(CURL *);
    CURL *easy;
} OpalCurl;

static void opal_http_open(OpalCurl *api) {
#if OPAL_WINDOWS
    HMODULE library = LoadLibraryExW(L"libcurl.dll", NULL, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
#define OPAL_CURL_SYMBOL(name) GetProcAddress(library, name)
#else
#if defined(__APPLE__)
    void *library = dlopen("/usr/lib/libcurl.4.dylib", RTLD_NOW | RTLD_LOCAL);
#else
    void *library = dlopen("libcurl.so.4", RTLD_NOW | RTLD_LOCAL);
#endif
#define OPAL_CURL_SYMBOL(name) dlsym(library, name)
#endif
    if (!library) return;
    curl_version_info_data *(*version)(CURLversion) = (void *)OPAL_CURL_SYMBOL("curl_version_info");
    if (!version) return;
    const curl_version_info_data *features = version(CURLVERSION_FIRST);
    /* Before 7.84.0 global initialization is not safe on concurrent lanes. */
    if (!features || features->version_num < 0x075400 ||
        !(features->features & CURL_VERSION_ASYNCHDNS) || !(features->features & (1 << 30))) return;
    api->init = (void *)OPAL_CURL_SYMBOL("curl_easy_init");
    api->cleanup = (void *)OPAL_CURL_SYMBOL("curl_easy_cleanup");
    api->reset = (void *)OPAL_CURL_SYMBOL("curl_easy_reset");
    api->set = (void *)OPAL_CURL_SYMBOL("curl_easy_setopt");
    api->info = (void *)OPAL_CURL_SYMBOL("curl_easy_getinfo");
    api->perform = (void *)OPAL_CURL_SYMBOL("curl_easy_perform");
#undef OPAL_CURL_SYMBOL
    if (api->init && api->cleanup && api->reset && api->set && api->info && api->perform)
        api->easy = api->init();
}

static size_t opal_http_append(OpalHttpPacket *packet, unsigned char **buffer, size_t *used,
                               size_t limit, const char *bytes, size_t size, size_t count) {
    if (!size || count > (limit - *used) / size) {
        packet->error = "HttpResponseSizeError";
        return 0;
    }
    size_t length = size * count;
    if (!length) return 0;
    unsigned char *next = realloc(*buffer, *used + length);
    if (!next) {
        packet->error = "AllocationFailureError";
        return 0;
    }
    memcpy(next + *used, bytes, length);
    *used += length;
    *buffer = next;
    return length;
}

static size_t opal_http_header(char *bytes, size_t size, size_t count, void *data) {
    OpalHttpPacket *packet = data;
    return opal_http_append(packet, &packet->headers, &packet->header_length,
                            OPAL_HTTP_HEADERS, bytes, size, count);
}

static size_t opal_http_body(char *bytes, size_t size, size_t count, void *data) {
    OpalHttpPacket *packet = data;
    return opal_http_append(packet, &packet->body, &packet->body_length,
                            packet->body_limit, bytes, size, count);
}

static int opal_http_progress(void *data, curl_off_t total, curl_off_t received,
                              curl_off_t upload, curl_off_t sent) {
    (void)total; (void)received; (void)upload; (void)sent;
    OpalHttpLane *lane = data;
    opal_worker_lock(&lane->worker);
    int stop = lane->packet->stopped;
    opal_worker_unlock(&lane->worker);
    return stop;
}

static const char *opal_http_transfer(OpalCurl *api, OpalHttpLane *lane, OpalHttpPacket *packet) {
    CURL *easy = api->easy;
    if (!easy) return "HttpConnectionError";
    api->reset(easy);
#define OPAL_SET(option, value) do { if (api->set(easy, CURLOPT_##option, value)) return "HttpProtocolError"; } while (0)
    OPAL_SET(URL, packet->uri);
    OPAL_SET(NOSIGNAL, 1L);
    OPAL_SET(NOPROXY, "127.0.0.1,localhost,::1");
    OPAL_SET(CONNECTTIMEOUT_MS, 4000L);
    OPAL_SET(TIMEOUT_MS, 10000L);
    OPAL_SET(MAXCONNECTS, 4L);
    OPAL_SET(USERAGENT, "Opalescent/1");
    OPAL_SET(SSL_VERIFYPEER, 1L);
    OPAL_SET(SSL_VERIFYHOST, 2L);
    OPAL_SET(FOLLOWLOCATION, 0L);
    OPAL_SET(DISALLOW_USERNAME_IN_URL, 1L);
    OPAL_SET(HEADERFUNCTION, opal_http_header);
    OPAL_SET(HEADERDATA, packet);
    OPAL_SET(WRITEFUNCTION, opal_http_body);
    OPAL_SET(WRITEDATA, packet);
    OPAL_SET(NOPROGRESS, 0L);
    OPAL_SET(XFERINFOFUNCTION, opal_http_progress);
    OPAL_SET(XFERINFODATA, lane);
#undef OPAL_SET
    CURLcode code = api->perform(easy);
    if (packet->error) return packet->error;
    switch (code) {
        case CURLE_OK:
            if (api->info(easy, CURLINFO_RESPONSE_CODE, &packet->status) || packet->status < 100 || packet->status > 599)
                return "HttpProtocolError";
            return NULL;
        case CURLE_URL_MALFORMAT: case CURLE_UNSUPPORTED_PROTOCOL: return "InvalidUriError";
        case CURLE_COULDNT_RESOLVE_HOST: case CURLE_COULDNT_RESOLVE_PROXY: return "HttpResolutionError";
        case CURLE_SSL_CONNECT_ERROR: case CURLE_PEER_FAILED_VERIFICATION:
        case CURLE_SSL_CACERT_BADFILE: case CURLE_SSL_CERTPROBLEM: return "HttpTlsError";
        case CURLE_OPERATION_TIMEDOUT: return "HttpDeadlineError";
        case CURLE_TOO_MANY_REDIRECTS: return "HttpRedirectError";
        case CURLE_OUT_OF_MEMORY: return "AllocationFailureError";
        case CURLE_COULDNT_CONNECT: case CURLE_RECV_ERROR: case CURLE_SEND_ERROR: return "HttpConnectionError";
        default: return "HttpProtocolError";
    }
}
#endif

static OPAL_WORKER_ENTRY opal_http_worker(void *data) {
    OpalHttpLane *lane = data;
#if !OPAL_WINDOWS
    /* NOSIGNAL delegates broken-pipe handling to this worker. Never change
     * the application's process-wide disposition or the owner thread mask. */
    sigset_t blocked;
    if (sigemptyset(&blocked) || sigaddset(&blocked, SIGPIPE) ||
        pthread_sigmask(SIG_BLOCK, &blocked, NULL)) abort();
#endif
#ifdef OPAL_HAS_CURL
    OpalCurl api = {0};
    opal_http_open(&api);
#endif
    opal_worker_lock(&lane->worker);
    while (!lane->closing) {
        OpalHttpPacket *packet = lane->packet;
        if (!packet || packet->done) {
            opal_worker_wait(&lane->worker, -1);
            continue;
        }
        int stop = packet->stopped;
        opal_worker_unlock(&lane->worker);
#ifdef OPAL_HAS_CURL
        if (!stop) packet->error = opal_http_transfer(&api, lane, packet);
        /* Clear callback data before the owner can reclaim the packet. */
        if (api.easy) api.reset(api.easy);
#else
        if (!stop) packet->error = "HttpConnectionError";
#endif
        opal_worker_lock(&lane->worker);
        packet->done = 1;
    }
    opal_worker_unlock(&lane->worker);
#ifdef OPAL_HAS_CURL
    if (api.easy) api.cleanup(api.easy);
#endif
    return 0;
}

static void opal_http_finish(OpalHttpPool *pool) {
    for (size_t i = 0; i < pool->count; ++i) {
        OpalHttpLane *lane = &pool->lanes[i];
        opal_worker_lock(&lane->worker);
        if (lane->packet) abort();
        lane->closing = 1;
        opal_worker_signal(&lane->worker);
        opal_worker_unlock(&lane->worker);
        opal_worker_join(&lane->worker);
    }
    free(pool);
}

static const char *opal_http_start(OpalHttpExchange *exchange) {
    const char *uri = exchange->packet->uri;
    size_t prefix = !strncmp(uri, "https://", 8) ? 8 : !strncmp(uri, "http://", 7) ? 7 : 0;
    if (!prefix || !uri[prefix] || strchr("/?#", uri[prefix])) return "InvalidUriError";
    for (const unsigned char *p = (const unsigned char *)uri; *p; ++p)
        if (*p <= 32 || *p == 127 || *p == '\\') return "InvalidUriError";
    OpalAsyncQueue *queue = opal_running_queue;
    if (queue->virtual_time) return "HttpConnectionError";
    if (!queue->http) {
        queue->http = calloc(1, sizeof(OpalHttpPool));
        if (!queue->http) return "AllocationFailureError";
        queue->finish_http = opal_http_finish;
    }
    OpalHttpPool *pool = queue->http;
    for (size_t i = 0; i < OPAL_HTTP_WORKERS; ++i) {
        OpalHttpLane *lane = &pool->lanes[i];
        if (i == pool->count) {
            ++pool->count;
            opal_worker_start(&lane->worker, opal_http_worker, lane);
        }
        opal_worker_lock(&lane->worker);
        if (!lane->packet) {
            exchange->lane = lane;
            lane->packet = exchange->packet;
            opal_worker_signal(&lane->worker);
        }
        opal_worker_unlock(&lane->worker);
        if (exchange->lane) return NULL;
    }
    return "HttpPoolFullError";
}

static int32_t opal_http_step(void *data) {
    OpalHttpExchange *exchange = data;
    OpalHttpPacket *packet = exchange->packet;
    int stop = opal_async_cancel_requested();
    if (!stop && !exchange->lane && !exchange->error) exchange->error = opal_http_start(exchange);
    if (exchange->lane) {
        OpalHttpLane *lane = exchange->lane;
        opal_worker_lock(&lane->worker);
        if (stop) packet->stopped = 1;
        int done = packet->done;
        if (done) lane->packet = NULL;
        opal_worker_unlock(&lane->worker);
        if (!done) {
            exchange->poll.armed = 0;
            exchange->poll.duration = 5;
            exchange->poll.drain_on_stop = 1;
            return OPAL_ASYNC_TIMER;
        }
        exchange->lane = NULL;
        exchange->error = packet->error;
        if (!stop && !exchange->error) {
            exchange->poll.result.value = opal_http_adopt(packet);
            if (!exchange->poll.result.value) exchange->error = "AllocationFailureError";
        }
    }
    opal_http_drop(data);
    if (stop) return OPAL_ASYNC_CANCELLED;
    exchange->poll.result.error = exchange->error;
    opal_async_publish(data, &exchange->poll.result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_get_bounded(const char *uri, int32_t limit) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalHttpExchange), opal_http_step);
    OpalHttpExchange *exchange = opal_async_frame(task);
    opal_async_set_cold_drop(task, opal_http_drop);
    size_t length = 0;
    while (length <= OPAL_HTTP_URI && uri[length]) ++length;
    if (limit < 0 || limit > OPAL_HTTP_BODY) exchange->error = "HttpResponseSizeError";
    else if (length > OPAL_HTTP_URI) exchange->error = "InvalidUriError";
    else {
        exchange->packet = calloc(1, sizeof(OpalHttpPacket));
        if (exchange->packet) exchange->packet->uri = malloc(length + 1);
        if (!exchange->packet || !exchange->packet->uri) exchange->error = "AllocationFailureError";
        else {
            exchange->packet->body_limit = (size_t)limit;
            memcpy(exchange->packet->uri, uri, length + 1);
        }
    }
    return task;
}

OpalAsyncTask *opal_async_get(const char *uri) {
    return opal_async_get_bounded(uri, OPAL_HTTP_BODY);
}
