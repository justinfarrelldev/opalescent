/* Test-only link hooks: expire the generated parent's deadline after the
 * child registers its defer and reaches the first yield. Freeze only the
 * supervisor's grace clock, so load cannot force a cooperative child. */
#include <assert.h>
#include <stdatomic.h>

static pthread_t notes_owner;
static struct timespec notes_before_dispatch;
static atomic_bool notes_owner_set, notes_child_ready, notes_child_reaped;

int __real_clock_gettime(clockid_t, struct timespec *);
int __wrap_clock_gettime(clockid_t clock, struct timespec *now) {
    int status = __real_clock_gettime(clock, now);
    if (!status && clock == CLOCK_MONOTONIC && atomic_load(&notes_owner_set)) {
        if (!pthread_equal(pthread_self(), notes_owner)) *now = notes_before_dispatch;
        else if (!atomic_load(&notes_child_ready)) *now = notes_before_dispatch;
        else now->tv_sec += 1;
    }
    return status;
}

int32_t __real_opal_async_loop_stop(void);
int32_t __wrap_opal_async_loop_stop(void) {
    static bool announced;
    if (opal_process_active_child && !announced) {
        const uint8_t marker = 0; /* Not rendered as an application diagnostic. */
        announced = true;
        alarm(5);
        assert(opal_isolated_child_diagnostic(opal_process_active_child, &marker, 1));
    }
    return __real_opal_async_loop_stop();
}

ssize_t __real_recv(int, void *, size_t, int);
ssize_t __wrap_recv(int fd, void *bytes, size_t size, int flags) {
    ssize_t count = __real_recv(fd, bytes, size, flags);
    if ((flags & MSG_TRUNC) && count == 1 && *(const uint8_t *)bytes == 0)
        assert(!atomic_exchange(&notes_child_ready, true));
    return count;
}

pid_t __real_waitpid(pid_t, int *, int);
pid_t __wrap_waitpid(pid_t pid, int *status, int options) {
    pid_t result = __real_waitpid(pid, status, options);
    if (result > 0) {
        assert(WIFEXITED(*status) && WEXITSTATUS(*status) == 0);
        assert(!atomic_exchange(&notes_child_reaped, true));
    }
    return result;
}

OpalAsyncTask *__real_opal_async_print_text_async(const char *);
OpalAsyncTask *__wrap_opal_async_print_text_async(const char *text) {
    assert(atomic_load(&notes_child_reaped));
    return __real_opal_async_print_text_async(text);
}

void __real_opal_async_run(OpalAsyncTask *);
void __wrap_opal_async_run(OpalAsyncTask *root) {
    if (opal_process_active_child) {
        __real_opal_async_run(root);
        return;
    }
    notes_owner = pthread_self();
    assert(!__real_clock_gettime(CLOCK_MONOTONIC, &notes_before_dispatch));
    assert(!atomic_exchange(&notes_owner_set, true));
    __real_opal_async_run(root);
    assert(atomic_load(&notes_child_ready) && atomic_load(&notes_child_reaped));
}
