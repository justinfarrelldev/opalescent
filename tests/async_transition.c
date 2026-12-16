/* A failed host open still owns an Opening epoch. Inject just the terminal
 * calls so the real coordinator and output registration paths run unchanged. */
#include <assert.h>
#include <unistd.h>
static uint64_t old_epoch;
static int host_attempts;
int __wrap_isatty(int fd) { return fd == STDIN_FILENO; }
int __wrap_tcgetattr(int fd, struct termios *settings) {
    (void)settings;
    assert(fd == STDIN_FILENO);
    ++host_attempts;
    assert(OPAL_TERMINAL_STATE == OPAL_TERMINAL_OPENING);
    assert(OPAL_TERMINAL_LEASE_EPOCH == old_epoch + 1);
    assert(opal_running_queue && !opal_running_queue->diagnostics.count);
    opal_async_diagnostic_string("not during opening");
    assert(!opal_running_queue->diagnostics.count);
    return -1;
}

static int32_t attempt(void *data) {
    (void)data;
    opal_async_diagnostic_string("not after rollback");
    assert(opal_running_queue->diagnostics.count == 1);
    assert(terminal_session_open_sync(NULL).error);
    assert(host_attempts == 1 && OPAL_TERMINAL_STATE == OPAL_TERMINAL_FREE);
    assert(OPAL_TERMINAL_LEASE_EPOCH == old_epoch + 1);
    return OPAL_ASYNC_DONE;
}

int main(void) {
    unsetenv("OPAL_TERMINAL_FAKE_BACKEND");
    old_epoch = OPAL_TERMINAL_LEASE_EPOCH;
    OpalAsyncTask *stale = opal_async_print_text_async("must never escape");
    OpalAsyncTask *opener = opal_async_new(1, attempt);
    opal_async_run(opener);
    opal_async_release(opener);
    opal_async_run(stale);
    OpalAsyncVoidResult *result = opal_async_take(stale);
    assert(result->error && !strcmp(result->error, "SinkClosedError"));
    opal_async_release(stale);
}
