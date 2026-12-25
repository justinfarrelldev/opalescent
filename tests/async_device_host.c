/* Linked into a disposable application fixture only. The production adapter
 * must pass the consent recipient, URI and byte limit across both boundaries. */
#include <assert.h>
static int device_calls, weather_calls;
int __real_posix_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *,
                       const posix_spawnattr_t *, char *const[], char *const[]);
int __wrap_posix_spawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *actions,
                       const posix_spawnattr_t *attr, char *const argv[], char *const env[]) {
    assert(++device_calls == 1 && !strcmp(path, "/usr/bin/python3"));
    assert(!strcmp(argv[6], "wttr.in") && !argv[7]);
    char *script = "import sys; sys.stdout.write('ready\\tOrlando\\tFL')";
    if (getenv("FIXTURE_DENY")) script = "import sys; sys.stdout.write('denied')";
    if (getenv("FIXTURE_STALL")) script = "import time; time.sleep(60)";
    char *args[] = {argv[0], argv[1], argv[2], argv[3], argv[4], script, argv[6], NULL};
    return __real_posix_spawn(pid, path, actions, attr, args, env);
}
static int32_t fixture_weather(void *data) {
    OpalAsyncTimer *timer = data;
    assert(device_calls == 1 && ++weather_calls == 1);
    OpalHttpPacket packet = {.status = 200, .body = (unsigned char *)"Rain", .body_length = 4};
    timer->result.value = opal_http_adopt(&packet);
    assert(timer->result.value);
    opal_async_publish(data, &timer->result);
    return OPAL_ASYNC_DONE;
}
OpalAsyncTask *__wrap_opal_async_get_bounded(const char *uri, int32_t limit) {
    assert(!strcmp(uri, "https://wttr.in/Orlando%2CFL?format=%25C&lang=en"));
    assert(limit == 256);
    return opal_async_new(sizeof(OpalAsyncTimer), fixture_weather);
}
