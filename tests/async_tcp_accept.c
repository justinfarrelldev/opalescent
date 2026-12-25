/* Linked only into the explicit loopback audit. Stop after the OS has
 * delivered a peer but before LLVM has installed its lexical obligation. */
#include <assert.h>
static unsigned accepted, closed_peers, closed_listeners;
static int injected;

int32_t __wrap_opal_async_child_cancelled(OpalAsyncTask *task) {
    if (task->resume == opal_tcp_step && !task->cancelled) {
        OpalTcpOperation *pull = opal_async_frame(task);
        assert(pull->kind == OPAL_TCP_ACCEPT && task->result && pull->result.value);
        assert(++accepted == closed_peers + 1);
        const char *at = getenv("FIXTURE_CANCEL_ACCEPT");
        if (at && accepted == (unsigned)atoi(at)) {
            injected = 1;
            opal_async_request_stop(opal_current_task);
        }
    }
    return opal_async_child_cancelled(task);
}

const char *__wrap___opal_using_cleanup_tcp_close(OpalTcpHandle *handle) {
    int fd = handle->fd;
    assert(fd >= 0 && !handle->active);
    if (handle->address) {
        assert(closed_peers == accepted);
        ++closed_listeners;
    } else ++closed_peers;
    const char *error = __opal_using_cleanup_tcp_close(handle);
    assert(!error && fcntl(fd, F_GETFD) < 0 && errno == EBADF);
    return error;
}

__attribute__((destructor)) static void verify_tcp_retirement(void) {
    assert(closed_listeners == 1 && accepted == closed_peers);
    assert(injected || accepted == 3);
    fputs("TCP owners balanced\n", stderr);
}
