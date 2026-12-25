/* Linked into a disposable application fixture only. The production adapter
 * must pass the consent recipient, URI and byte limit across both boundaries. */
#include <assert.h>
static int device_calls, weather_calls;
int __real_pthread_create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
int __wrap_pthread_create(pthread_t *thread, const pthread_attr_t *attr,
                          void *(*run)(void *), void *context) {
    if (run == opal_device_worker && getenv("FIXTURE_BUSY")) return EAGAIN;
    return __real_pthread_create(thread, attr, run, context);
}
int __real_posix_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *,
                       const posix_spawnattr_t *, char *const[], char *const[]);
int __wrap_posix_spawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *actions,
                       const posix_spawnattr_t *attr, char *const argv[], char *const env[]) {
    assert(!getenv("FIXTURE_OFFLINE") && !getenv("FIXTURE_OVERRIDE"));
    assert(++device_calls == 1 && !strcmp(path, "/usr/bin/python3"));
    assert(!strcmp(argv[6], "wttr.in") && !argv[7]);
    char *script = "import sys; sys.stdout.write('ready\\tOrlando\\tFL')";
    if (getenv("FIXTURE_CHOICE")) script =
        "import sys,os; ns={'__name__':'fixture'};exec(sys.argv[2],ns);"
        "exec(open('permission.py').read(),ns)";
    if (getenv("FIXTURE_DENY")) script = "import sys; sys.stdout.write('denied')";
    /* Run the actual cancellation handler and dialog lifecycle, substituting
     * only the desktop command. Do not run the provider's __main__ block. */
    if (getenv("FIXTURE_STALL")) script =
        "import sys; ns={'__name__':'fixture'};exec(sys.argv[2],ns);"
        "ns['dialog']([sys.executable,'-I','-S','-c',"
        "\"import time,pathlib,os;pathlib.Path('dialog.pid').write_text(str(os.getpid()));time.sleep(60)\"])";
    if (getenv("FIXTURE_CATALOG")) script =
        "import sys; source=sys.argv[2]; entry='answer = desktop(sys.argv[1])';"
        "assert source.count(entry)==1;"
        "exec(source.replace(entry,\"answer = resolve(lambda:dialog(['/usr/bin/printf','Allow once']),"
        "lambda:(1,1),lambda:(Path('approved').touch(),open('catalog.fifo'))[1])\"))";
    char *args[] = {argv[0], argv[1], argv[2], argv[3], argv[4], script, argv[6], argv[5], NULL};
    return __real_posix_spawn(pid, path, actions, attr, args, env);
}
static int32_t fixture_weather(void *data) {
    OpalAsyncTimer *timer = data;
    assert(device_calls == (getenv("FIXTURE_OVERRIDE") ? 0 : 1) && ++weather_calls == 1);
    OpalHttpPacket packet = {.status = 200, .body = (unsigned char *)"Rain", .body_length = 4};
    timer->result.value = opal_http_adopt(&packet);
    assert(timer->result.value);
    opal_async_publish(data, &timer->result);
    return OPAL_ASYNC_DONE;
}
OpalAsyncTask *__wrap_opal_async_get_bounded(const char *uri, int32_t limit) {
    assert(!getenv("FIXTURE_OFFLINE") && !getenv("FIXTURE_CATALOG"));
    assert(!strcmp(uri, "https://wttr.in/Orlando%2CFL?format=%25C&lang=en"));
    assert(limit == 256);
    return opal_async_new(sizeof(OpalAsyncTimer), fixture_weather);
}
