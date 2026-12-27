/* Linker-only observer. The normal application has no test backend or flags. */
#include <assert.h>
#include <stdarg.h>
#include <stdatomic.h>
static _Atomic unsigned opened, closed, resolved;
static pid_t resolver;
#include "async_download_window.h"
#include "async_download_task.h"

__attribute__((constructor)) static void check_download(void) {
    if (getenv("CHECK_DOWNLOAD_TASKS")) {
        download_tasks(getenv("CHECK_DOWNLOAD_TASKS"));
        exit(0);
    }
    if (getenv("CHECK_DOWNLOAD_WINDOW")) {
        download_window(0);
        download_window(1);
        download_window(2);
        download_stop_before_body();
        fputs("HTTP pull window and abandoned callback balanced\n", stderr);
    }
}

/* Observe the still-live packet immediately before its private allocation
 * is retired. No elapsed-time guess about which turn received the stop. */
void __real_free(void *);
void __wrap_free(void *memory) {
    if (memory && opal_current_task && opal_current_task->resume == opal_http_step &&
        opal_current_task->stop_requested && getenv("FIXTURE_INTERRUPT")) {
        OpalHttpExchange *exchange = opal_async_frame(opal_current_task);
        OpalHttpPacket *packet = exchange->packet;
        if (packet && packet->upload == memory && exchange->scanned == 524287) {
            assert(packet->upload_length && packet->upload_length < exchange->scanned);
            assert(!packet->done && !exchange->lane && !exchange->reservation);
            fprintf(stderr, "cancelled private upload prefix: %zu bytes\n", packet->upload_length);
        }
    }
    __real_free(memory);
}
void *__real_calloc(size_t, size_t);
void *__wrap_calloc(size_t count, size_t size) {
    if (count == 1 && size == sizeof(OpalCurl) && getenv("FIXTURE_BACKEND_OOM")) return NULL;
    return __real_calloc(count, size);
}
/* Exercise the joined fallback even on machines that ship c-ares. */
static curl_version_info_data *(*installed_version)(CURLversion);
static curl_version_info_data *threaded_version(CURLversion age) {
    static curl_version_info_data pinned;
    curl_version_info_data *actual = installed_version(age);
    pinned.version_num = actual->version_num;
    pinned.features = actual->features;
    pinned.ares = NULL;
    return &pinned;
}
int __real_posix_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *,
                       const posix_spawnattr_t *, char *const[], char *const[]);
int __wrap_posix_spawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *actions,
                       const posix_spawnattr_t *attr, char *const argv[], char *const env[]) {
    assert(!strcmp(path, "/usr/bin/getent"));
    assert(!strcmp(argv[1], "ahosts") && !strcmp(argv[2], "--"));
    assert(!strcmp(argv[3], getenv("FIXTURE_PROXY") ? "weather.invalid" : "localhost") && !argv[4]);
    ++resolved;
    if (getenv("FIXTURE_STALL")) {
        char *sleep[] = {"/usr/bin/sleep", "60", NULL};
        int result = __real_posix_spawn(pid, sleep[0], actions, attr, sleep, env);
        assert(!result);
        resolver = *pid;
        return result;
    }
    if (getenv("FIXTURE_MULTIPLE") || getenv("FIXTURE_PROXY")) {
        char *addresses[] = {"/usr/bin/printf", "127.0.0.2 STREAM a\n127.0.0.1 STREAM b\n", NULL};
        return __real_posix_spawn(pid, addresses[0], actions, attr, addresses, env);
    }
    return __real_posix_spawn(pid, path, actions, attr, argv, env);
}
/* Exercise the real buffered request and redirect loop without opening any
 * socket. The double is installed by this fixture's linker wrapper only. */
static _Atomic unsigned scripted_hops;
static _Thread_local struct {
    const char *uri;
    void *header_data, *body_data;
    long timeout, verify_peer, verify_host, follow;
    size_t (*header)(char *, size_t, size_t, void *);
    size_t (*body)(char *, size_t, size_t, void *);
} scripted;

static CURLcode scripted_option(CURL *easy, CURLoption option, ...) {
    (void)easy;
    va_list args;
    va_start(args, option);
    switch (option) {
        case CURLOPT_URL: scripted.uri = va_arg(args, const char *); break;
        case CURLOPT_TIMEOUT_MS: scripted.timeout = va_arg(args, long); break;
        case CURLOPT_SSL_VERIFYPEER: scripted.verify_peer = va_arg(args, long); break;
        case CURLOPT_SSL_VERIFYHOST: scripted.verify_host = va_arg(args, long); break;
        case CURLOPT_FOLLOWLOCATION: scripted.follow = va_arg(args, long); break;
        case CURLOPT_HEADERDATA: scripted.header_data = va_arg(args, OpalHttpPacket *); break;
        case CURLOPT_WRITEDATA: scripted.body_data = va_arg(args, void *); break;
        case CURLOPT_HEADERFUNCTION: scripted.header = va_arg(args, curl_write_callback); break;
        case CURLOPT_WRITEFUNCTION: scripted.body = va_arg(args, curl_write_callback); break;
        default: break;
    }
    va_end(args);
    return CURLE_OK;
}

static CURLcode scripted_info(CURL *easy, CURLINFO info, ...) {
    (void)easy;
    assert(info == CURLINFO_RESPONSE_CODE);
    va_list args;
    va_start(args, info);
    *va_arg(args, long *) = 200;
    va_end(args);
    return CURLE_OK;
}

static size_t scripted_header(char *line) {
    return scripted.header(line, 1, strlen(line), scripted.header_data);
}

static _Thread_local long first_hop_timeout;

static CURLcode scripted_perform(CURL *easy) {
    (void)easy;
    assert(scripted.verify_peer == 1 && scripted.verify_host == 2 && !scripted.follow);
    assert(scripted.timeout > 0 && scripted.timeout <= 10000);
    unsigned hop = scripted_hops++;
    if (hop == 0) {
        first_hop_timeout = scripted.timeout;
        assert(!strcmp(scripted.uri, "http://127.0.0.1:1/script/start"));
        if (!strcmp(getenv("CHECK_HTTP_SCRIPT"), "unmet")) return CURLE_RECV_ERROR;
        assert(scripted_header("HTTP/1.1 103 Early Hints\r\n") > 0);
        assert(scripted_header("Location: wrong-interim-target\r\n") > 0);
        assert(scripted_header("\r\n") == 2);
        assert(scripted_header("HTTP/1.1 302 Found\r\n") > 0);
        assert(scripted_header("Location: final\r\n") > 0);
        assert(scripted_header("\r\n") == 0);
        return CURLE_WRITE_ERROR;
    }
    assert(hop == 1 && scripted.timeout <= first_hop_timeout);
    assert(!strcmp(scripted.uri, "http://127.0.0.1:1/script/final"));
    assert(scripted_header("HTTP/1.1 200 OK\r\n") > 0);
    assert(scripted_header("\r\n") == 2);
    assert(scripted.body("x", 1, 1, scripted.body_data) == 1);
    return CURLE_OK;
}

static CURLcode (*installed_perform)(CURL *);
static CURLcode (*installed_option)(CURL *, CURLoption, ...);

static CURLcode trust_fixture_ca(CURL *easy) {
    assert(installed_option(easy, CURLOPT_CAINFO, getenv("CHECK_HTTP_CA")) == CURLE_OK);
    return installed_perform(easy);
}

static _Atomic(void *) backend;
void *__real_dlopen(const char *, int);
void *__real_dlsym(void *, const char *);
int __real_dlclose(void *);

void *__wrap_dlopen(const char *path, int mode) {
    void *library = __real_dlopen(path, mode);
    if (path && !strcmp(path, "libcurl.so.4")) {
        assert(library);
        backend = library;
        ++opened;
    }
    return library;
}
static CURLUcode exhausted_url(CURLU *url, CURLUPart part, const char *text, unsigned flags) {
    (void)url; (void)part; (void)text; (void)flags;
    return CURLUE_OUT_OF_MEMORY;
}
static CURLcode exhausted_option(CURL *easy, CURLoption option, ...) {
    (void)easy; (void)option;
    return CURLE_OUT_OF_MEMORY;
}
void *__wrap_dlsym(void *library, const char *symbol) {
    if (library == backend && getenv("CHECK_HTTP_CA") && !strcmp(symbol, "curl_easy_perform")) {
        installed_option = (void *)__real_dlsym(library, "curl_easy_setopt");
        installed_perform = (void *)__real_dlsym(library, symbol);
        assert(installed_option && installed_perform);
        return (void *)trust_fixture_ca;
    }
    if (library == backend && getenv("CHECK_HTTP_SCRIPT")) {
        if (!strcmp(symbol, "curl_easy_setopt")) return (void *)scripted_option;
        if (!strcmp(symbol, "curl_easy_getinfo")) return (void *)scripted_info;
        if (!strcmp(symbol, "curl_easy_perform")) return (void *)scripted_perform;
    }
    if (library == backend && !strcmp(symbol, "curl_url_set") && getenv("FIXTURE_URL_OOM"))
        return (void *)exhausted_url;
    if (library == backend && !strcmp(symbol, "curl_easy_setopt") && getenv("FIXTURE_OPTION_OOM"))
        return (void *)exhausted_option;
    if (library == backend && !strcmp(symbol, "curl_version_info")) {
        if (getenv("FIXTURE_REJECT")) return NULL;
        installed_version = (void *)__real_dlsym(library, symbol);
        return (void *)threaded_version;
    }
    return __real_dlsym(library, symbol);
}
int __wrap_dlclose(void *library) {
    if (library == backend) ++closed;
    return __real_dlclose(library);
}
__attribute__((destructor)) static void balanced_http_lifetime(void) {
    fprintf(stderr, "backend: %u opening(s), %u release(s)\n", opened, closed);
    unsigned expected = getenv("CHECK_DOWNLOAD_TASKS") ? 2 : getenv("FIXTURE_BACKEND_OOM") ? 0 : 1;
    assert(opened == expected && closed == opened);
    if (getenv("CHECK_HTTP_SCRIPT")) {
        assert(scripted_hops == 2);
        fputs("scripted HTTP redirects consumed in order\n", stderr);
    }
    if (getenv("FIXTURE_STALL")) {
        assert(resolved == 1 && resolver > 0);
        assert(waitpid(resolver, NULL, WNOHANG) == -1 && errno == ECHILD);
    } else if (getenv("FIXTURE_NAME")) assert(resolved == 4);
    else assert(!resolved);
}
