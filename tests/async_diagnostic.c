/* The owner may change coordinator state between admission and dispatch.
 * Even returning to the same state must invalidate the old batch. */
#include <assert.h>
#include <fcntl.h>
#include <unistd.h>

static int32_t trace(void *data) {
    (void)data;
    for (int state = OPAL_TERMINAL_FREE; state <= OPAL_TERMINAL_FAILED_CLOSE_RECOVERY; ++state) {
        opal_terminal_transition(state);
        size_t before = opal_running_queue->diagnostics.count;
        opal_async_diagnostic_string("old");
        assert(opal_running_queue->diagnostics.count == before + (size_t)diagnostic_lane_allows());
    }
    opal_terminal_transition(OPAL_TERMINAL_FREE);
    opal_async_diagnostic_string("revoked");
    opal_terminal_transition(OPAL_TERMINAL_OPENING);
    opal_terminal_transition(OPAL_TERMINAL_FREE);
    opal_async_diagnostic_string("line\n\033\342\200\256");
    opal_async_diagnostic_string("\xFF\xED\xA0\x80\xF4\x90\x80\x80\xE0\x80\x80\xF0\x9F\x8C\xA5");
    char huge[512];
    memset(huge, 'a', sizeof(huge) - 1);
    huge[sizeof(huge) - 1] = 0;
    opal_async_diagnostic_string(huge);
    for (int i = 0; i < OPAL_DIAGNOSTIC_CAPACITY; ++i) opal_async_diagnostic_string("x");
    assert(opal_running_queue->diagnostics.dropped == 3);
    return OPAL_ASYNC_DONE;
}

static int32_t stalled(void *data) {
    (void)data;
    opal_async_diagnostic_string("drop rather than delaying shutdown");
    return OPAL_ASYNC_DONE;
}

static void full_pipe(void) {
    int sink[2];
    assert(!pipe(sink));
    assert(!fcntl(sink[1], F_SETFL, O_NONBLOCK));
    char bytes[4096] = {0};
    while (write(sink[1], bytes, sizeof(bytes)) == sizeof(bytes)) {}
    assert(errno == EAGAIN);
    assert(!fcntl(sink[1], F_SETFL, 0));
    assert(dup2(sink[1], STDOUT_FILENO) == STDOUT_FILENO);
    close(sink[1]);
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *root = opal_async_new(1, stalled);
    opal_async_schedule(&queue, root);
    opal_async_drain(&queue);
    assert(queue.diagnostics.dropped == 1);
    assert(!(fcntl(STDOUT_FILENO, F_GETFL) & O_NONBLOCK));
    opal_async_release(root);
    close(sink[0]);
}

int main(void) {
    full_pipe();
    int sink[2];
    assert(pipe(sink) == 0);
    assert(dup2(sink[1], STDOUT_FILENO) == STDOUT_FILENO);
    close(sink[1]);
    OpalAsyncTask *root = opal_async_new(1, trace);
    opal_async_run(root);
    opal_async_release(root);
    close(STDOUT_FILENO);
    char output[4096] = {0};
    assert(read(sink[0], output, sizeof(output) - 1) > 0);
    assert(!strstr(output, "old") && !strstr(output, "revoked"));
    assert(strstr(output, "line\\x0A\\x1B\\u{202E}\n"));
    assert(strstr(output, "\\xFF\\xED\\xA0\\x80\\xF4\\x90\\x80\\x80\\xE0\\x80\\x80\xF0\x9F\x8C\xA5\n"));
    assert(strstr(output, "...[truncated]"));
    close(sink[0]);
    return 0;
}
