/* Linker-only observer. The normal application has no test backend or flags. */
#include <assert.h>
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
    if (getenv("FIXTURE_STALL")) {
        assert(resolved == 1 && resolver > 0);
        assert(waitpid(resolver, NULL, WNOHANG) == -1 && errno == ECHILD);
    } else if (getenv("FIXTURE_NAME")) assert(resolved == 4);
    else assert(!resolved);
}
