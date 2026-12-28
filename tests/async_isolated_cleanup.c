/* Appended only to the generated fixture's runtime translation unit.
 * Observe real launch, blocking sleep and reap; no hooks ship with the runtime. */
#include <assert.h>
#include <stdatomic.h>

static pthread_t cleanup_owner;
static atomic_bool cleanup_owner_set, blocking_ready, child_reaped;
static atomic_int cleanup_child;
static struct timespec before_dispatch;
static _Thread_local uint64_t service_tick_ms, half_close_ms;
static _Thread_local bool half_closed, sent_kill;
static unsigned timeout_reports, deferred_calls;

int __real_clock_gettime(clockid_t, struct timespec *);
int __wrap_clock_gettime(clockid_t clock, struct timespec *now) {
    int result = __real_clock_gettime(clock, now);
    if (!result && clock == CLOCK_MONOTONIC && atomic_load(&cleanup_owner_set)) {
        if (pthread_equal(pthread_self(), cleanup_owner)) {
            /* Keep the parent's deadline pending until the generated child
             * reaches native sleep. The supervisor's grace uses real time. */
            if (!atomic_load(&blocking_ready)) *now = before_dispatch;
            else now->tv_sec += 1;
        } else {
            service_tick_ms = (uint64_t)now->tv_sec * 1000 + (uint64_t)now->tv_nsec / 1000000;
        }
    }
    return result;
}

int __real_nanosleep(const struct timespec *, struct timespec *);
int __wrap_nanosleep(const struct timespec *request, struct timespec *remaining) {
    if (request->tv_sec == 5 && !request->tv_nsec) {
        assert(!atomic_load(&cleanup_owner_set));
        /* Signal at the libc boundary, inside the real sleep_ms_sync call.
         * The existing diagnostic channel drops the binary marker at delivery. */
        const unsigned char entered = 0;
        assert(send(OPAL_ISOLATED_CHILD_DIAGNOSTICS, &entered, 1, MSG_NOSIGNAL) == 1);
    }
    return __real_nanosleep(request, remaining);
}

ssize_t __real_recv(int, void *, size_t, int);
ssize_t __wrap_recv(int fd, void *bytes, size_t size, int flags) {
    ssize_t count = __real_recv(fd, bytes, size, flags);
    if ((flags & MSG_TRUNC) && count == 1 && *(const unsigned char *)bytes == 0)
        assert(!atomic_exchange(&blocking_ready, true));
    return count;
}

int __real_posix_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *,
    const posix_spawnattr_t *, char *const[], char *const[]);
int __wrap_posix_spawn(pid_t *pid, const char *image, const posix_spawn_file_actions_t *actions,
    const posix_spawnattr_t *attrs, char *const argv[], char *const env[]) {
    assert(atomic_load(&cleanup_owner_set) && !pthread_equal(pthread_self(), cleanup_owner));
    assert(!strcmp(image, "/proc/self/exe") && !strcmp(argv[1], OPAL_ISOLATED_CHILD_ARGUMENT));
    int result = __real_posix_spawn(pid, image, actions, attrs, argv, env);
    assert(!result && *pid > 0 && !atomic_exchange(&cleanup_child, *pid));
    return result;
}

int __real_shutdown(int, int);
int __wrap_shutdown(int fd, int how) {
    int result = __real_shutdown(fd, how);
    if (atomic_load(&cleanup_child) > 0 && how == SHUT_WR) {
        assert(!result && atomic_load(&blocking_ready) && !half_closed);
        half_closed = true;
        half_close_ms = service_tick_ms;
    }
    return result;
}

int __real_kill(pid_t, int);
int __wrap_kill(pid_t pid, int signal) {
    assert(pid == atomic_load(&cleanup_child) && signal == SIGKILL && !sent_kill);
    assert(half_closed && service_tick_ms >= half_close_ms + OPAL_PROCESS_GRACE_MS);
    int result = __real_kill(pid, signal);
    assert(!result);
    sent_kill = true;
    return result;
}

pid_t __real_waitpid(pid_t, int *, int);
pid_t __wrap_waitpid(pid_t pid, int *status, int options) {
    assert(pid == atomic_load(&cleanup_child) && options == WNOHANG && !atomic_load(&child_reaped));
    pid_t result = __real_waitpid(pid, status, options);
    if (result == pid) {
        assert(sent_kill && WIFSIGNALED(*status) && WTERMSIG(*status) == SIGKILL);
        atomic_store(&child_reaped, true);
    }
    return result;
}

OpalAsyncTask *__real_opal_async_print_text_async(const char *);
OpalAsyncTask *__wrap_opal_async_print_text_async(const char *text) {
    /* Assert at the generated parent's observation, not at a later teardown
     * that could hide a child still live when the timeout became visible. */
    assert(atomic_load(&child_reaped));
    if (!strcmp(text, "TimeoutError\n")) assert(++timeout_reports == 1 && !deferred_calls);
    else {
        assert(!strcmp(text, "parent cleanup\n") && timeout_reports == 1);
        assert(++deferred_calls == 1);
    }
    return __real_opal_async_print_text_async(text);
}

void __real_opal_async_run(OpalAsyncTask *);
void __wrap_opal_async_run(OpalAsyncTask *root) {
    cleanup_owner = pthread_self();
    assert(!__real_clock_gettime(CLOCK_MONOTONIC, &before_dispatch));
    assert(!atomic_exchange(&cleanup_owner_set, true));
    __real_opal_async_run(root);
    assert(timeout_reports == 1 && deferred_calls == 1);
    int status;
    assert(__real_waitpid(atomic_load(&cleanup_child), &status, WNOHANG) == -1 && errno == ECHILD);
    fputs("isolated cleanup audit: grace, SIGKILL, reap, TimeoutError, one parent defer\n", stderr);
}
