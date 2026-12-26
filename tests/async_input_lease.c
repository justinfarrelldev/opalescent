/* Included by the worker sanitizer fixture. The pipe remains open and empty
 * even when the poll wrapper reports stale readiness. */
#include <assert.h>
#include <stdatomic.h>
static atomic_int stale_ready, stale_read;
int __real_poll(struct pollfd *, nfds_t, int);
int __wrap_poll(struct pollfd *fds, nfds_t count, int timeout) {
    if (count == 1 && fds[0].fd == STDIN_FILENO && atomic_exchange(&stale_ready, 0)) {
        fds[0].revents = POLLIN;
        return 1;
    }
    return __real_poll(fds, count, timeout);
}
ssize_t __real_read(int, void *, size_t);
ssize_t __wrap_read(int fd, void *data, size_t length) {
    if (fd == STDIN_FILENO) {
        assert(fcntl(fd, F_GETFL) & O_NONBLOCK);
        atomic_store(&stale_read, 1);
    }
    return __real_read(fd, data, length);
}

static void *competing_executor(void *unused) {
    (void)unused;
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    OpalAsyncTask *task = opal_async_take_input_async();
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    assert(opal_input_step(opal_async_frame(task)) == OPAL_ASYNC_DONE);
    task->state = OPAL_COMPLETE;
    OpalAsyncVoidResult *result = opal_async_take(task);
    assert(!result->value && !strcmp(result->error, "StandardInputReadError"));
    opal_async_release(task);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    return NULL;
}

static void check_input_lease(void) {
    int saved = dup(STDIN_FILENO), ends[2];
    assert(!pipe(ends) && dup2(ends[0], STDIN_FILENO) == STDIN_FILENO);
    int flags = fcntl(ends[0], F_GETFL);
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    OpalAsyncTask *task = opal_async_take_input_async();
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    assert(opal_input_step(opal_async_frame(task)) == OPAL_ASYNC_TIMER);
    pthread_t competitor;
    assert(!pthread_create(&competitor, NULL, competing_executor, NULL));
    assert(!pthread_join(competitor, NULL));
    atomic_store(&stale_ready, 1);
    while (!atomic_load(&stale_read)) sched_yield();
    opal_async_request_stop(task);
    int action;
    do { action = opal_input_step(opal_async_frame(task)); } while (action == OPAL_ASYNC_TIMER);
    assert(action == OPAL_ASYNC_CANCELLED && fcntl(ends[0], F_GETFL) == flags);
    task->state = OPAL_COMPLETE;
    task->cancelled = 1;
    opal_async_release(task);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    if (saved >= 0) { assert(dup2(saved, STDIN_FILENO) == STDIN_FILENO); close(saved); }
    close(ends[0]);
    close(ends[1]);
}
