/* Buffered HTTP. The scheduler owns exchange frames and RC values. A worker
 * may see only its raw packet, never a task pointer, string or Bytes object. */
#if defined(__has_include)
# if __has_include(<curl/curl.h>)
#  include <curl/curl.h>
#  if LIBCURL_VERSION_NUM >= 0x075400
#   define OPAL_HAS_CURL 1
#  endif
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
    struct OpalHttpPool *pool;
    OpalHttpPacket *packet;
    int closing;
} OpalHttpLane;

typedef struct OpalHttpPool {
    OpalHttpLane lanes[OPAL_HTTP_WORKERS];
#ifdef OPAL_HAS_CURL
    struct OpalCurl *backend;
    int attempted;
#ifdef OPAL_CHECKED_IMAGE
    OpalHostSerialize serialize;
#endif
#endif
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
/* Only workers take the loader lock. A pool owns one backend reference and
 * one matching global init. Each lane gets a private easy handle. */
#if defined(OPAL_CHECKED_IMAGE)
#define OPAL_HTTP_SERIALIZE(pool, action) (pool)->serialize(action, pool)
#elif OPAL_WINDOWS
static SRWLOCK opal_http_lock = SRWLOCK_INIT;
#define OPAL_HTTP_ENTER() AcquireSRWLockExclusive(&opal_http_lock)
#define OPAL_HTTP_LEAVE() ReleaseSRWLockExclusive(&opal_http_lock)
#else
static pthread_mutex_t opal_http_lock = PTHREAD_MUTEX_INITIALIZER;
#define OPAL_HTTP_ENTER() do { if (pthread_mutex_lock(&opal_http_lock)) abort(); } while (0)
#define OPAL_HTTP_LEAVE() do { if (pthread_mutex_unlock(&opal_http_lock)) abort(); } while (0)
#endif

#ifndef OPAL_CHECKED_IMAGE
#define OPAL_HTTP_SERIALIZE(pool, action) do { OPAL_HTTP_ENTER(); action(pool); OPAL_HTTP_LEAVE(); } while (0)
#endif

typedef struct OpalCurl {
    void *library;
    void (*release)(void);
    CURLU *(*url)(void);
    CURLUcode (*url_set)(CURLU *, CURLUPart, const char *, unsigned);
#if defined(__GNUC__) || defined(__clang__)
    __typeof__(&curl_url_get) url_get;
#else
    CURLUcode (*url_get)(CURLU *, CURLUPart, char **, unsigned);
#endif
    void (*url_cleanup)(CURLU *);
    void (*deallocate)(void *);
    struct curl_slist resolution;
    char entry[512];
    int cares;
    CURL *(*init)(void);
    void (*cleanup)(CURL *);
    void (*reset)(CURL *);
    CURLcode (*set)(CURL *, CURLoption, ...);
    CURLcode (*info)(CURL *, CURLINFO, ...);
    CURLcode (*perform)(CURL *);
    CURL *easy;
} OpalCurl;

static void opal_http_close(OpalCurl *api) {
    if (!api) return;
    if (api->release) api->release();
    if (api->library) {
#if OPAL_WINDOWS
        FreeLibrary((HMODULE)api->library);
#else
        dlclose(api->library);
#endif
    }
    free(api);
}

static OpalCurl *opal_http_open(void) {
    OpalCurl *api = calloc(1, sizeof(*api));
    if (!api) return NULL;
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
    api->library = library;
    if (!library) goto failed;
    curl_version_info_data *(*version)(CURLversion) = (void *)OPAL_CURL_SYMBOL("curl_version_info");
    CURLcode (*initialize)(long) = (void *)OPAL_CURL_SYMBOL("curl_global_init");
    void (*release)(void) = (void *)OPAL_CURL_SYMBOL("curl_global_cleanup");
    if (!version || !initialize || !release) goto failed;
    const curl_version_info_data *features = version(CURLVERSION_SECOND);
    /* Before 7.84.0 global initialization is not safe on concurrent lanes. */
    if (!features || features->version_num < 0x075400 ||
        !(features->features & CURL_VERSION_ASYNCHDNS) || !(features->features & (1 << 30))) goto failed;
    api->cares = features->ares != NULL;
    api->url = (void *)OPAL_CURL_SYMBOL("curl_url");
    api->url_set = (void *)OPAL_CURL_SYMBOL("curl_url_set");
    api->url_get = (void *)OPAL_CURL_SYMBOL("curl_url_get");
    api->url_cleanup = (void *)OPAL_CURL_SYMBOL("curl_url_cleanup");
    api->deallocate = (void *)OPAL_CURL_SYMBOL("curl_free");
    api->init = (void *)OPAL_CURL_SYMBOL("curl_easy_init");
    api->cleanup = (void *)OPAL_CURL_SYMBOL("curl_easy_cleanup");
    api->reset = (void *)OPAL_CURL_SYMBOL("curl_easy_reset");
    api->set = (void *)OPAL_CURL_SYMBOL("curl_easy_setopt");
    api->info = (void *)OPAL_CURL_SYMBOL("curl_easy_getinfo");
    api->perform = (void *)OPAL_CURL_SYMBOL("curl_easy_perform");
#undef OPAL_CURL_SYMBOL
    if (!api->url || !api->url_set || !api->url_get || !api->url_cleanup || !api->deallocate ||
        !api->init || !api->cleanup || !api->reset || !api->set || !api->info || !api->perform ||
        initialize(CURL_GLOBAL_DEFAULT) != CURLE_OK) goto failed;
    api->release = release;
    return api;
failed:
    opal_http_close(api);
    return NULL;
}

static void opal_http_acquire_backend(void *data) {
    OpalHttpPool *pool = data;
    if (!pool->attempted) {
        pool->attempted = 1;
        pool->backend = opal_http_open();
    }
}

static void opal_http_release_backend(void *data) {
    OpalHttpPool *pool = data;
    opal_http_close(pool->backend);
    pool->backend = NULL;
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

#if !OPAL_WINDOWS
#include <arpa/inet.h>
#endif
/* A checked host can reap arbitrary children behind our back. A numeric
 * PID is not a cancellation capability in that environment. Require c-ares
 * for named hosts there, leaving literal addresses resolver-free. */
#if defined(__linux__) && !defined(OPAL_CHECKED_IMAGE)
#define OPAL_HTTP_SYSTEM_RESOLVER 1
#include <spawn.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <unistd.h>
extern char **environ;

/* libc name service plugins have no portable stop operation. Run the system
 * lookup in a directly owned helper, never in a detached resolver thread.
 * Only a numeric address may enter the curl cache. */
static const char *opal_http_lookup(OpalHttpLane *lane, char *host, char *address) {
    const char *failure = "HttpResolutionError";
    int pipes[2];
    if (pipe2(pipes, O_CLOEXEC | O_NONBLOCK)) return failure;
    posix_spawn_file_actions_t actions;
    if (posix_spawn_file_actions_init(&actions)) goto close_pipe;
    pid_t pid;
    char *args[] = {"/usr/bin/getent", "ahosts", "--", host, NULL};
    int error = posix_spawn_file_actions_adddup2(&actions, pipes[1], STDOUT_FILENO) ||
        posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null", O_RDONLY, 0) ||
        posix_spawn_file_actions_addopen(&actions, STDERR_FILENO, "/dev/null", O_WRONLY, 0) ||
        posix_spawn(&pid, args[0], &actions, NULL, args, environ);
    posix_spawn_file_actions_destroy(&actions);
    if (error) goto close_pipe;
    int64_t began, now;
    int timed = opal_monotonic_time_ms(&began) == 0;
    int status;
    for (;;) {
        pid_t result = waitpid(pid, &status, WNOHANG);
        if (result == pid) {
            if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) break;
            char response[128];
            ssize_t count = read(pipes[0], response, sizeof(response));
            if (count <= 0) break;
            char *end = memchr(response, ' ', (size_t)count);
            if (!end) break;
            *end = 0;
            unsigned char binary[16];
            if (inet_pton(AF_INET, response, binary) == 1) strcpy(address, response);
            else if (inet_pton(AF_INET6, response, binary) == 1 && strlen(response) < INET6_ADDRSTRLEN)
                snprintf(address, INET6_ADDRSTRLEN + 2, "[%s]", response);
            else break;
            failure = NULL;
            break;
        }
        if (result < 0 && errno != EINTR) break;
        if (opal_http_progress(lane, 0, 0, 0, 0) || !timed || opal_monotonic_time_ms(&now) || now - began >= 4000) {
            kill(pid, SIGKILL);
            while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
            failure = "HttpDeadlineError";
            break;
        }
        opal_sleep_ms(5);
    }
close_pipe:
    close(pipes[1]);
    close(pipes[0]);
    return failure;
}
#endif

/* The URL API has already normalized numeric hosts. Avoid requiring a new
 * Winsock link just to distinguish an IPv4 literal from a DNS name. */
static int opal_http_ipv4(const char *text) {
    for (int i = 0; i < 4; ++i) {
        unsigned value = 0, digits = 0;
        while (*text >= '0' && *text <= '9') {
            if (++digits > 3) return 0;
            value = value * 10 + (unsigned)(*text++ - '0');
        }
        if (!digits || value > 255) return 0;
        if (i != 3 && *text++ != '.') return 0;
    }
    return *text == 0;
}

static const char *opal_http_resolve(OpalCurl *api, OpalHttpLane *lane, OpalHttpPacket *packet) {
    CURLU *url = api->url();
    if (!url) return "AllocationFailureError";
    char *host = NULL, *port = NULL;
    const char *error = "InvalidUriError";
    if (api->url_set(url, CURLUPART_URL, packet->uri, 0) ||
        api->url_get(url, CURLUPART_HOST, &host, 0) ||
        api->url_get(url, CURLUPART_PORT, &port, CURLU_DEFAULT_PORT)) goto done;
    if (!*host || strlen(host) > 253 || *host == '-' || *host == '+') goto done;
    for (const char *p = host; *p; ++p) {
        if (!((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') ||
              (*p >= '0' && *p <= '9') || *p == '.' || *p == '-')) goto done;
    }
    const char *address = host;
#ifdef OPAL_HTTP_SYSTEM_RESOLVER
    char resolved[INET6_ADDRSTRLEN + 2];
#endif
    if (!opal_http_ipv4(host)) {
#ifdef OPAL_HTTP_SYSTEM_RESOLVER
        error = opal_http_lookup(lane, host, resolved);
        if (error) goto done;
        address = resolved;
#else
        (void)lane;
        error = "HttpResolutionError";
        goto done;
#endif
    }
    /* '+' makes the mapping expire rather than growing a permanent cache. */
    int size = snprintf(api->entry, sizeof(api->entry), "+%s:%s:%s", host, port, address);
    if (size <= 0 || (size_t)size >= sizeof(api->entry)) {
        error = "InvalidUriError";
        goto done;
    }
    api->resolution.data = api->entry;
    error = NULL;
done:
    api->deallocate(host);
    api->deallocate(port);
    api->url_cleanup(url);
    return error;
}

/* Never let an internal resolver thread escape easy cleanup. */
static int opal_http_no_resolver(void *resolver, void *reserved, void *data) {
    (void)resolver; (void)reserved; (void)data;
    return 1;
}

static const char *opal_http_transfer(OpalCurl *api, OpalHttpLane *lane, OpalHttpPacket *packet) {
    CURL *easy = api->easy;
    if (!easy) return "HttpConnectionError";
    api->reset(easy);
#define OPAL_SET(option, value) do { if (api->set(easy, CURLOPT_##option, value)) return "HttpProtocolError"; } while (0)
    OPAL_SET(URL, packet->uri);
    /* c-ares is driven and cancelled by curl itself. Other builds must
     * consume a pre-resolved cache entry or fail before starting DNS. */
    if (!api->cares) {
        const char *error = opal_http_resolve(api, lane, packet);
        if (error) return error;
        OPAL_SET(DNS_CACHE_TIMEOUT, 1L);
        OPAL_SET(RESOLVE, &api->resolution);
        OPAL_SET(RESOLVER_START_FUNCTION, opal_http_no_resolver);
    }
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
    OpalHttpPool *pool = lane->pool;
    OPAL_HTTP_SERIALIZE(pool, opal_http_acquire_backend);
    if (pool->backend) api = *pool->backend;
    if (api.init) api.easy = api.init();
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
    /* Reverse-order shutdown makes lane zero the last backend user. */
    if (lane == pool->lanes) {
        OPAL_HTTP_SERIALIZE(pool, opal_http_release_backend);
    }
#endif
    return 0;
}

static void opal_http_finish(OpalHttpPool *pool) {
    for (size_t i = pool->count; i > 0; --i) {
        OpalHttpLane *lane = &pool->lanes[i - 1];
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
#if defined(OPAL_HAS_CURL) && defined(OPAL_CHECKED_IMAGE)
        queue->http->serialize = opal_host_serialize;
#endif
    }
    OpalHttpPool *pool = queue->http;
    for (size_t i = 0; i < OPAL_HTTP_WORKERS; ++i) {
        OpalHttpLane *lane = &pool->lanes[i];
        if (i == pool->count) {
            lane->pool = pool;
            if (!opal_worker_try_start(&lane->worker, opal_http_worker, lane)) return "HttpPoolFullError";
            ++pool->count;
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
