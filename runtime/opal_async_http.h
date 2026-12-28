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
       OPAL_HTTP_BODY = 1024 * 1024, OPAL_HTTP_WORKERS = 4,
       OPAL_HTTP_IDLE_CONNECTIONS = 4, OPAL_HTTP_REDIRECTS = 5,
       OPAL_HTTP_GZIP_LIMIT = 16 * 1024 * 1024,
       OPAL_HTTP_DEADLINE_MS = 10000, OPAL_HTTP_CONNECT_MS = 4000 };

typedef struct {
    int32_t status;
    OpalBytes *headers, *body;
} OpalHttpResponse;

/* Local inspection borrows the immutable response. Neither operation
 * consults the transport or retains an independent body reference. */
const char *opal_std_http_ensure_success(const OpalHttpResponse *response) {
    return response->status >= 200 && response->status < 300 ? NULL : "HttpStatusError";
}

const OpalBytes *opal_std_http_body(const OpalHttpResponse *response) {
    return response->body;
}

/* Scheduler-side ownership only. A worker must receive a bounded byte
 * snapshot, never a pointer to this object or either of its children. */
typedef struct {
    OpalBytes *bytes;
    char *text;
    void *provider;
} OpalHttpBody;

static void opal_http_payload_drop(void *data, void ***stack, size_t *top, size_t *cap) {
    OpalHttpBody *body = data;
    if (body->bytes) opal_rc_drop_child(body->bytes, stack, top, cap);
    else {
        opal_string_release(body->text);
        opal_unpin_address(body->provider);
    }
}

OpalHttpBody *opal_async_text_body(char *text) {
    OpalHttpBody *body = opal_rc_alloc(sizeof(*body), opal_http_payload_drop);
    if (!body) abort();
    *body = (OpalHttpBody){.text = text, .provider = opal_pin_string_image(text)};
    opal_string_retain(text);
    return body;
}

OpalHttpBody *opal_async_bytes_body(OpalBytes *bytes) {
    OpalHttpBody *body = opal_rc_alloc(sizeof(*body), opal_http_payload_drop);
    if (!body) abort();
    *body = (OpalHttpBody){.bytes = bytes};
    opal_rc_inc(bytes);
    return body;
}

typedef enum {
    OPAL_HTTP_GET, OPAL_HTTP_HEAD, OPAL_HTTP_OPTIONS, OPAL_HTTP_DELETE,
    OPAL_HTTP_POST, OPAL_HTTP_PUT, OPAL_HTTP_PATCH
} OpalHttpMethod;

typedef struct {
    OpalHttpMethod method;
    struct OpalHttpWindow *stream;
    unsigned char *upload;
    size_t upload_length;
    int binary;
    char *uri;
    unsigned char *headers, *body;
    size_t header_length, header_capacity, header_bytes;
    size_t body_length, body_capacity, body_limit, decoded;
    size_t location_offset, location_length;
    long status;
    const char *error;
    int headers_complete, content_encoding, chunked;
    int stopped, cancel_seen, done;
} OpalHttpPacket;

typedef struct {
    OpalWorker worker;
    struct OpalHttpPool *pool;
    OpalHttpPacket *packet;
    int closing;
    int reserved; /* Owner only, including the upload preparation turns. */
} OpalHttpLane;

typedef struct OpalHttpPool {
    OpalHttpLane lanes[OPAL_HTTP_WORKERS];
#ifdef OPAL_HAS_CURL
    struct OpalCurl *backend;
    const char *startup_error;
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
    OpalHttpLane *lane, *reservation;
    OpalHttpBody *payload;
    size_t scanned;
    const char *error;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    struct OpalHttpScript *script;
#endif
} OpalHttpExchange;

static void opal_http_drop(void *data) {
    OpalHttpExchange *exchange = data;
    OpalHttpPacket *packet = exchange->packet;
    if (exchange->reservation) {
        exchange->reservation->reserved = 0;
        exchange->reservation = NULL;
    }
    if (exchange->payload) {
        opal_rc_dec(exchange->payload);
        exchange->payload = NULL;
    }
    if (!packet) return;
    free(packet->upload);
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

#include "opal_http_gzip.h"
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
    struct curl_slist resolution, target, media;
    char entry[1024];
    char mapping[160];
    int cares;
    OpalHttpZlib zlib;
    CURL *(*init)(void);
    void (*cleanup)(CURL *);
    void (*reset)(CURL *);
    CURLcode (*set)(CURL *, CURLoption, ...);
    CURLcode (*info)(CURL *, CURLINFO, ...);
    CURLcode (*perform)(CURL *);
    CURL *easy;
} OpalCurl;

typedef struct {
    OpalHttpPacket *packet;
    OpalHttpGzip gzip;
} OpalHttpWire;

static void opal_http_close(OpalCurl *api) {
    if (!api) return;
    opal_http_zlib_close(&api->zlib);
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

static OpalCurl *opal_http_open(const char **error) {
    OpalCurl *api = calloc(1, sizeof(*api));
    if (!api) {
        *error = "AllocationFailureError";
        return NULL;
    }
    *error = "HttpConnectionError";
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
        !api->init || !api->cleanup || !api->reset || !api->set || !api->info || !api->perform) goto failed;
    CURLcode initialized = initialize(CURL_GLOBAL_DEFAULT);
    if (initialized == CURLE_OUT_OF_MEMORY) *error = "AllocationFailureError";
    if (initialized != CURLE_OK) goto failed;
    *error = NULL;
    api->release = release;
    opal_http_zlib_open(&api->zlib);
    return api;
failed:
    opal_http_close(api);
    return NULL;
}

static void opal_http_acquire_backend(void *data) {
    OpalHttpPool *pool = data;
    if (!pool->attempted) {
        pool->attempted = 1;
        pool->backend = opal_http_open(&pool->startup_error);
    }
}

static void opal_http_release_backend(void *data) {
    OpalHttpPool *pool = data;
    opal_http_close(pool->backend);
    pool->backend = NULL;
}

static size_t opal_http_append(OpalHttpPacket *packet, unsigned char **buffer, size_t *used,
                               size_t *capacity, size_t limit, const char *bytes, size_t length) {
    if (length > limit - *used) {
        packet->error = "HttpResponseSizeError";
        return 0;
    }
    if (*used + length > *capacity) {
        size_t grown = *capacity ? *capacity * 2 : 256;
        if (grown < *used + length) grown = *used + length;
        if (grown > limit) grown = limit;
        unsigned char *next = realloc(*buffer, grown);
        if (!next) {
            packet->error = "AllocationFailureError";
            return 0;
        }
        *buffer = next;
        *capacity = grown;
    }
    memcpy(*buffer + *used, bytes, length);
    *used += length;
    return length;
}

#endif
#include "opal_http_window.h"
#include "opal_http_client_headers.h"
#ifdef OPAL_HAS_CURL
static size_t opal_http_body(char *bytes, size_t size, size_t count, void *data) {
    OpalHttpPacket *packet = data;
    if (!size || !count || !packet->headers_complete) return 0;
    size_t limit = packet->stream ? SIZE_MAX : packet->body_limit - packet->body_length;
    if (packet->content_encoding == OPAL_HTTP_GZIP && limit > OPAL_HTTP_GZIP_LIMIT - packet->decoded)
        limit = OPAL_HTTP_GZIP_LIMIT - packet->decoded;
    if (count > limit / size) {
        packet->error = "HttpResponseSizeError";
        return 0;
    }
    size_t length = size * count;
    if (packet->content_encoding == OPAL_HTTP_GZIP) packet->decoded += length;
    if (packet->stream) return opal_download_body(packet, bytes, length);
    return opal_http_append(packet, &packet->body, &packet->body_length, &packet->body_capacity,
                            packet->body_limit, bytes, length);
}

static size_t opal_http_wire_body(char *bytes, size_t size, size_t count, void *data) {
    OpalHttpWire *wire = data;
    if (wire->packet->content_encoding != OPAL_HTTP_GZIP)
        return opal_http_body(bytes, size, count, wire->packet);
    if (!size || !count || count > SIZE_MAX / size) return 0;
    return opal_http_gzip_push(&wire->gzip, wire->packet, bytes, size * count, opal_http_body);
}

static int opal_http_progress(void *data, curl_off_t total, curl_off_t received,
                              curl_off_t upload, curl_off_t sent) {
    (void)total; (void)received; (void)upload; (void)sent;
    OpalHttpLane *lane = data;
    OpalHttpPacket *packet = lane->packet;
    opal_worker_lock(&lane->worker);
    int stop = packet->stopped;
    opal_worker_unlock(&lane->worker);
    if (stop) packet->cancel_seen = 1;
    return stop;
}

static long opal_http_remaining(int64_t began, long budget) {
    int64_t now;
    if (opal_monotonic_time_ms(&now) || now < began) return 0;
    uint64_t elapsed = (uint64_t)now - (uint64_t)began;
    return elapsed < (uint64_t)budget ? budget - (long)elapsed : 0;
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

/* Preserve resolver order, skipping duplicate datagram/raw rows. Bound both
 * the helper output and the number of fallback addresses handed to curl. */
static int opal_http_addresses(int fd, char *addresses, size_t capacity) {
    char response[8193];
    ssize_t count = read(fd, response, sizeof(response) - 1);
    if (count <= 0) return 0;
    response[count] = 0;
    size_t used = 0, found = 0;
    for (char *line = response; *line && found < 12;) {
        char *end = strchr(line, '\n');
        if (!end) break;
        *end = 0;
        char *ip = line;
        line = end + 1;
        char *kind = strpbrk(ip, " \t");
        if (!kind) continue;
        *kind++ = 0;
        kind += strspn(kind, " \t");
        if (strncmp(kind, "STREAM", 6)) continue;
        unsigned char binary[16];
        int ipv6 = inet_pton(AF_INET6, ip, binary) == 1;
        if (!ipv6 && inet_pton(AF_INET, ip, binary) != 1) continue;
        int size = snprintf(addresses + used, capacity - used, ipv6 ? "%s[%s]" : "%s%s",
                            used ? "," : "", ip);
        if (size <= 0 || (size_t)size >= capacity - used) return 0;
        used += (size_t)size;
        ++found;
    }
    return found != 0;
}

/* libc name service plugins have no portable stop operation. Run the system
 * lookup in a directly owned helper, never in a detached resolver thread.
 * Only a numeric address may enter the curl cache. */
static const char *opal_http_lookup(OpalHttpLane *lane, char *host, char *address,
                                    size_t capacity, long budget) {
    const char *failure = "HttpResolutionError";
    if (!opal_worker_can_reap()) return failure;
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
            if (opal_http_addresses(pipes[0], address, capacity)) failure = NULL;
            break;
        }
        if (result < 0 && errno != EINTR) break;
        if (opal_http_progress(lane, 0, 0, 0, 0) || !timed || opal_monotonic_time_ms(&now) || now - began >= budget) {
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

static const char *opal_http_resolve(OpalCurl *api, OpalHttpLane *lane, const char *uri, long budget) {
    CURLU *url = api->url();
    if (!url) return "AllocationFailureError";
    char *host = NULL, *port = NULL;
    const char *error = "InvalidUriError";
    CURLUcode code = api->url_set(url, CURLUPART_URL, uri, CURLU_DISALLOW_USER);
    if (!code) code = api->url_get(url, CURLUPART_HOST, &host, 0);
    if (!code) code = api->url_get(url, CURLUPART_PORT, &port, CURLU_DEFAULT_PORT);
    if (code) {
        if (code == CURLUE_OUT_OF_MEMORY) error = "AllocationFailureError";
        goto done;
    }
    if (!*host || strlen(host) > 253 || *host == '-' || *host == '+') goto done;
    int ipv6 = *host == '[' && host[strlen(host) - 1] == ']';
    for (const char *p = host; !ipv6 && *p; ++p) {
        if (!((*p >= 'a' && *p <= 'z') || (*p >= 'A' && *p <= 'Z') ||
              (*p >= '0' && *p <= '9') || *p == '.' || *p == '-')) goto done;
    }
    const char *address = host;
#ifdef OPAL_HTTP_SYSTEM_RESOLVER
    char resolved[640];
#endif
    const char *key = host;
    api->target.data = NULL;
    if (ipv6) {
        /* Older curl releases cannot key RESOLVE by IPv6 literal. Use a
         * private connection target without changing Host or TLS identity. */
        if (strlen(host) > 48 || strspn(host + 1, "0123456789abcdefABCDEF:.") != strlen(host) - 2)
            goto done;
        strcpy(api->mapping, "::v6-");
        size_t offset = strlen(api->mapping);
        for (const char *p = host + 1; *p != ']'; ++p)
            api->mapping[offset++] = *p == ':' ? '-' : *p;
        strcpy(api->mapping + offset, ".invalid");
        key = api->mapping + 2;
        api->target.data = api->mapping;
    } else if (!opal_http_ipv4(host)) {
#ifdef OPAL_HTTP_SYSTEM_RESOLVER
        error = opal_http_lookup(lane, host, resolved, sizeof(resolved), budget);
        if (error) goto done;
        address = resolved;
#else
        (void)lane; (void)budget;
        error = "HttpResolutionError";
        goto done;
#endif
    }
    /* '+' makes the mapping expire rather than growing a permanent cache. */
    int size = snprintf(api->entry, sizeof(api->entry), "+%s:%s:%s", key, port, address);
    if (ipv6) strcat(api->mapping, ":");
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

static const char *opal_http_perform(OpalCurl *api, OpalHttpLane *lane, OpalHttpWire *wire,
                                     const char *uri, int64_t began) {
    OpalHttpPacket *packet = wire->packet;
    if (opal_http_progress(lane, 0, 0, 0, 0)) return NULL;
    if (!api->easy && api->init) api->easy = api->init();
    CURL *easy = api->easy;
    if (!easy) return lane->pool->startup_error ? lane->pool->startup_error : "AllocationFailureError";
    api->reset(easy);
#define OPAL_SET(option, value) do { \
    CURLcode status = api->set(easy, CURLOPT_##option, value); \
    if (status == CURLE_OUT_OF_MEMORY) return "AllocationFailureError"; \
    if (status != CURLE_OK) return "HttpProtocolError"; \
} while (0)
    OPAL_SET(URL, uri);
    /* Set every transfer up after reset. HEAD must change the protocol
     * state machine, not only the spelling of the request line. */
    switch (packet->method) {
        case OPAL_HTTP_GET: break;
        case OPAL_HTTP_HEAD: OPAL_SET(NOBODY, 1L); break;
        case OPAL_HTTP_OPTIONS: OPAL_SET(CUSTOMREQUEST, "OPTIONS"); break;
        case OPAL_HTTP_DELETE: OPAL_SET(CUSTOMREQUEST, "DELETE"); break;
        case OPAL_HTTP_POST: case OPAL_HTTP_PUT: case OPAL_HTTP_PATCH:
            /* Do not let curl retry a write on a stale pooled connection
             * or resubmit a refused multiplexed stream. No redirects. */
            OPAL_SET(FRESH_CONNECT, 1L);
            OPAL_SET(HTTP_VERSION, (long)CURL_HTTP_VERSION_1_1);
            api->media.data = packet->binary ? "Content-Type: application/octet-stream"
                                             : "Content-Type: text/plain; charset=utf-8";
            OPAL_SET(HTTPHEADER, &api->media);
            OPAL_SET(POSTFIELDSIZE_LARGE, (curl_off_t)packet->upload_length);
            OPAL_SET(POSTFIELDS, (char *)packet->upload);
            if (packet->method == OPAL_HTTP_PUT) OPAL_SET(CUSTOMREQUEST, "PUT");
            if (packet->method == OPAL_HTTP_PATCH) OPAL_SET(CUSTOMREQUEST, "PATCH");
            break;
    }
    /* c-ares is driven and cancelled by curl itself. Other builds must
     * consume a pre-resolved cache entry or fail before starting DNS. */
    long remaining = opal_http_remaining(began, OPAL_HTTP_DEADLINE_MS);
    if (!remaining) return "HttpDeadlineError";
    if (!api->cares) {
        long budget = remaining < OPAL_HTTP_CONNECT_MS ? remaining : OPAL_HTTP_CONNECT_MS;
        const char *error = opal_http_resolve(api, lane, uri, budget);
        if (packet->cancel_seen || error) return packet->cancel_seen ? NULL : error;
        remaining = opal_http_remaining(began, OPAL_HTTP_DEADLINE_MS);
        if (!remaining) return "HttpDeadlineError";
        OPAL_SET(DNS_CACHE_TIMEOUT, 1L);
        OPAL_SET(RESOLVE, &api->resolution);
        if (api->target.data) OPAL_SET(CONNECT_TO, &api->target);
        OPAL_SET(RESOLVER_START_FUNCTION, opal_http_no_resolver);
        /* The joined fallback resolves the origin only. Never hand a proxy
         * hostname to the library's threaded resolver. */
        OPAL_SET(PROXY, "");
    } else if (!getenv("no_proxy") && !getenv("NO_PROXY")) {
        OPAL_SET(NOPROXY, "127.0.0.1,localhost,::1");
    }
    OPAL_SET(NOSIGNAL, 1L);
    OPAL_SET(CONNECTTIMEOUT_MS, remaining < OPAL_HTTP_CONNECT_MS ? remaining : (long)OPAL_HTTP_CONNECT_MS);
    /* The stream owner times each outstanding demand, never consumer work. */
    OPAL_SET(TIMEOUT_MS, packet->stream ? 0L : remaining);
    OPAL_SET(MAXCONNECTS, (long)OPAL_HTTP_IDLE_CONNECTIONS);
    OPAL_SET(USERAGENT, "Opalescent/1");
    OPAL_SET(SSL_VERIFYPEER, 1L);
    OPAL_SET(SSL_VERIFYHOST, 2L);
    OPAL_SET(SSLVERSION, (long)CURL_SSLVERSION_TLSv1_2);
    OPAL_SET(FOLLOWLOCATION, 0L);
    OPAL_SET(DISALLOW_USERNAME_IN_URL, 1L);
    OPAL_SET(NETRC, (long)CURL_NETRC_IGNORED);
    OPAL_SET(ACCEPT_ENCODING, api->zlib.available ? "gzip" : "identity");
    OPAL_SET(HTTP_CONTENT_DECODING, 0L);
    /* Proxy CONNECT headers are not an origin response. */
    OPAL_SET(SUPPRESS_CONNECT_HEADERS, 1L);
    OPAL_SET(HEADERFUNCTION, opal_http_header);
    OPAL_SET(HEADERDATA, packet);
    OPAL_SET(WRITEFUNCTION, opal_http_wire_body);
    OPAL_SET(WRITEDATA, (void *)wire);
    OPAL_SET(NOPROGRESS, 0L);
    OPAL_SET(XFERINFOFUNCTION, opal_http_progress);
    OPAL_SET(XFERINFODATA, lane);
#undef OPAL_SET
    if (opal_http_progress(lane, 0, 0, 0, 0)) return NULL;
    CURLcode code = api->perform(easy);
    opal_http_gzip_drop(&wire->gzip);
    if (packet->error) return packet->error;
    if (packet->cancel_seen && (code == CURLE_ABORTED_BY_CALLBACK || code == CURLE_WRITE_ERROR)) return NULL;
    if (code == CURLE_WRITE_ERROR && packet->headers_complete && packet->location_offset) return NULL;
    switch (code) {
        case CURLE_OK: {
            long status;
            if (!packet->headers_complete || api->info(easy, CURLINFO_RESPONSE_CODE, &status) ||
                status != packet->status || (packet->content_encoding == OPAL_HTTP_GZIP && !wire->gzip.ended))
                return "HttpProtocolError";
            return NULL;
        }
        case CURLE_URL_MALFORMAT: case CURLE_UNSUPPORTED_PROTOCOL: return "InvalidUriError";
        case CURLE_COULDNT_RESOLVE_HOST: case CURLE_COULDNT_RESOLVE_PROXY: return "HttpResolutionError";
        case CURLE_SSL_CONNECT_ERROR: case CURLE_PEER_FAILED_VERIFICATION:
        case CURLE_SSL_CACERT_BADFILE: case CURLE_SSL_CERTPROBLEM: case CURLE_SSL_CIPHER:
        case CURLE_SSL_ISSUER_ERROR: case CURLE_SSL_CRL_BADFILE: case CURLE_SSL_CLIENTCERT:
            return "HttpTlsError";
        case CURLE_OPERATION_TIMEDOUT: return "HttpDeadlineError";
        case CURLE_TOO_MANY_REDIRECTS: return "HttpRedirectError";
        case CURLE_OUT_OF_MEMORY: return "AllocationFailureError";
        case CURLE_GOT_NOTHING: case CURLE_COULDNT_CONNECT:
        case CURLE_RECV_ERROR: case CURLE_SEND_ERROR: return "HttpConnectionError";
        default: return "HttpProtocolError";
    }
}

static void opal_http_retire_easy(OpalCurl *api) {
    if (api->easy) api->cleanup(api->easy);
    api->easy = NULL;
}

static const char *opal_http_transfer(OpalCurl *api, OpalHttpLane *lane, OpalHttpWire *wire) {
    OpalHttpPacket *packet = wire->packet;
    int64_t began;
    if (opal_monotonic_time_ms(&began)) return "HttpDeadlineError";
    char redirected[OPAL_HTTP_URI + 1];
    const char *uri = packet->uri;
    for (unsigned hops = 0;; ++hops) {
        const char *error = opal_http_perform(api, lane, wire, uri, began);
        if (error || packet->cancel_seen) return error;
        if ((!packet->stream || packet->location_offset) && !opal_http_remaining(began, OPAL_HTTP_DEADLINE_MS))
            return "HttpDeadlineError";
        if (!packet->location_offset) return NULL;
        if (hops == OPAL_HTTP_REDIRECTS) return "HttpRedirectError";
        error = opal_http_redirect_target(api, packet, uri, redirected);
        if (error) return error;
        /* No redirect inherits request-specific options, and no unread
         * intermediate response travels back into the connection cache. */
        opal_http_retire_easy(api);
        uri = redirected;
        packet->headers_complete = packet->content_encoding = packet->chunked = 0;
        packet->header_length = packet->location_offset = packet->location_length = 0;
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
        OpalHttpWire wire = {.packet = packet, .gzip = {.api = &api.zlib}};
        if (!stop) packet->error = opal_http_transfer(&api, lane, &wire);
        /* Only a completed, successful transfer can contribute to reuse.
         * Retire on observed stop or failure before releasing raw storage. */
        if (packet->error || packet->cancel_seen) opal_http_retire_easy(&api);
        else if (api.easy) api.reset(api.easy);
#else
        if (!stop) packet->error = "HttpConnectionError";
#endif
        opal_worker_lock(&lane->worker);
        if (packet->stream) opal_download_stamp(packet->stream);
        packet->done = 1;
    }
    opal_worker_unlock(&lane->worker);
#ifdef OPAL_HAS_CURL
    opal_http_retire_easy(&api);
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
        if (lane->packet || lane->reserved) abort();
        lane->closing = 1;
        opal_worker_signal(&lane->worker);
        opal_worker_unlock(&lane->worker);
        opal_worker_join(&lane->worker);
    }
    free(pool);
}

#ifdef OPAL_VIRTUAL_TEST_REPLAY
static int opal_http_prepare(OpalHttpExchange *exchange);
#include "opal_testing_http.h"
#endif

static const char *opal_http_reserve(OpalHttpExchange *exchange) {
    if (!opal_http_uri_scheme(exchange->packet->uri)) return "InvalidUriError";
    OpalAsyncQueue *queue = opal_running_queue;
    if (queue->virtual_time) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
        opal_testing_http_dispatch(exchange->packet, 0);
#endif
        return "HttpConnectionError";
    }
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
        if (lane->reserved) continue;
        opal_worker_lock(&lane->worker);
        if (!lane->packet) {
            exchange->reservation = lane;
            lane->reserved = 1;
        }
        opal_worker_unlock(&lane->worker);
        if (exchange->reservation) return NULL;
    }
    return "HttpPoolFullError";
}

/* Reserve before allocating: only four raw upload buffers can be live.
 * Size text without looking past its terminator. A pending prefix stays
 * private to the exchange until the final byte has been copied. */
static int opal_http_prepare(OpalHttpExchange *exchange) {
    enum { CHUNK = 16384 };
    OpalHttpBody *body = exchange->payload;
    OpalHttpPacket *packet = exchange->packet;
    if (!body) return 1;
    if (!packet->upload) {
        if (body->bytes) exchange->scanned = body->bytes->length;
        else {
            size_t end = exchange->scanned + CHUNK;
            while (exchange->scanned < end && exchange->scanned <= OPAL_HTTP_BODY &&
                   body->text[exchange->scanned]) ++exchange->scanned;
            if (exchange->scanned == end) return 0;
        }
        if (exchange->scanned > OPAL_HTTP_BODY) {
            exchange->error = "HttpRequestSizeError";
            return 1;
        }
        packet->binary = body->bytes != NULL;
        packet->upload = malloc(exchange->scanned ? exchange->scanned : 1);
        if (!packet->upload) {
            exchange->error = "AllocationFailureError";
            return 1;
        }
    }
    size_t offset = packet->upload_length, count = exchange->scanned - offset;
    if (count > CHUNK) count = CHUNK;
    const unsigned char *source = body->bytes ? body->bytes->data : (unsigned char *)body->text;
    if (count) memcpy(packet->upload + offset, source + offset, count);
    packet->upload_length += count;
    return packet->upload_length == exchange->scanned;
}

static void opal_http_dispatch(OpalHttpExchange *exchange) {
    OpalHttpLane *lane = exchange->reservation;
    exchange->lane = lane;
    exchange->reservation = NULL;
    lane->reserved = 0;
    opal_worker_lock(&lane->worker);
    lane->packet = exchange->packet;
    opal_worker_signal(&lane->worker);
    opal_worker_unlock(&lane->worker);
}

static int32_t opal_http_finish_step(OpalHttpExchange *exchange, int stop) {
    opal_http_drop(exchange);
    if (stop) return OPAL_ASYNC_CANCELLED;
    exchange->poll.result.error = exchange->error;
    opal_async_publish(exchange, &exchange->poll.result);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_http_step(void *data) {
    OpalHttpExchange *exchange = data;
    OpalHttpPacket *packet = exchange->packet;
    int stop = opal_async_cancel_requested();
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (opal_running_queue->virtual_time) {
        int32_t action = opal_testing_http_step(exchange, stop);
        return action == OPAL_ASYNC_DONE ? opal_http_finish_step(exchange, stop) : action;
    }
#endif
    if (!stop && !exchange->lane && !exchange->error) {
        if (!exchange->reservation) exchange->error = opal_http_reserve(exchange);
        if (!exchange->error && !opal_http_prepare(exchange)) return OPAL_ASYNC_YIELD;
        if (!exchange->error) opal_http_dispatch(exchange);
    }
    if (exchange->lane) {
        OpalHttpLane *lane = exchange->lane;
        opal_worker_lock(&lane->worker);
        if (stop && !packet->done) {
            packet->stopped = 1;
            opal_worker_signal(&lane->worker);
        }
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
        if (stop && exchange->error) opal_async_stage_note(opal_current_task, exchange->error, OPAL_CHILD_NOTE);
        if (!stop && !exchange->error) {
            exchange->poll.result.value = opal_http_adopt(packet);
            if (!exchange->poll.result.value) exchange->error = "AllocationFailureError";
        }
    }
    return opal_http_finish_step(exchange, stop);
}

static void opal_http_capture(OpalAsyncTask *task, OpalHttpMethod method, const char *uri, int32_t limit) {
    OpalHttpExchange *exchange = opal_async_frame(task);
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    opal_http_script_locked = 1;
#endif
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
            exchange->packet->method = method;
            exchange->packet->body_limit = (size_t)limit;
            memcpy(exchange->packet->uri, uri, length + 1);
        }
    }
}

#include "opal_async_download.h"

static OpalAsyncTask *opal_http_request(OpalHttpMethod method, const char *uri, int32_t limit) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalHttpExchange), opal_http_step);
    opal_http_capture(task, method, uri, limit);
    return task;
}

/* The checked nominal request has one pointer field. Snapshot its share
 * now; a later source assignment cannot replace the cold request's body. */
static OpalAsyncTask *opal_http_upload(OpalHttpMethod method, const char *uri, const void *request) {
    OpalAsyncTask *task = opal_http_request(method, uri, OPAL_HTTP_BODY);
    OpalHttpExchange *exchange = opal_async_frame(task);
    memcpy(&exchange->payload, request, sizeof(exchange->payload));
    opal_rc_inc(exchange->payload);
    return task;
}
OpalAsyncTask *opal_async_post(const char *uri, const void *request) {
    return opal_http_upload(OPAL_HTTP_POST, uri, request);
}
OpalAsyncTask *opal_async_put(const char *uri, const void *request) {
    return opal_http_upload(OPAL_HTTP_PUT, uri, request);
}
OpalAsyncTask *opal_async_patch(const char *uri, const void *request) {
    return opal_http_upload(OPAL_HTTP_PATCH, uri, request);
}

OpalAsyncTask *opal_async_get_bounded(const char *uri, int32_t limit) {
    return opal_http_request(OPAL_HTTP_GET, uri, limit);
}
OpalAsyncTask *opal_async_get(const char *uri) {
    return opal_async_get_bounded(uri, OPAL_HTTP_BODY);
}
OpalAsyncTask *opal_async_head(const char *uri) {
    return opal_http_request(OPAL_HTTP_HEAD, uri, OPAL_HTTP_BODY);
}
OpalAsyncTask *opal_async_options(const char *uri) {
    return opal_http_request(OPAL_HTTP_OPTIONS, uri, OPAL_HTTP_BODY);
}
OpalAsyncTask *opal_async_delete(const char *uri) {
    return opal_http_request(OPAL_HTTP_DELETE, uri, OPAL_HTTP_BODY);
}
