/* Linked only by async_tcp_accept.sh. Exercise an interrupted reply, a
 * whole-frame timeout and SIGINT during a different incomplete request. */
#include <assert.h>
#include <signal.h>

ssize_t __real_send(int, const void *, size_t, int);
ssize_t __real_recv(int, void *, size_t, int);
static unsigned sent_prefix;
static int lost_reply, pending_shutdown;
static int64_t header_deadline, stalled_deadline;
static uint64_t header_alarm;
static int failed_decode;

void __real_opal_std_bytes_decode_utf8_chunked(FsStringResult *, const OpalBytes *, int32_t (*)(void));
void __wrap_opal_std_bytes_decode_utf8_chunked(FsStringResult *out, const OpalBytes *bytes,
                                               int32_t (*poll)(void)) {
    static const char query[] = "CREATE TABLE retry (id INT);";
    if (!failed_decode && bytes->length == sizeof(query) - 1 &&
        !memcmp(bytes->data, query, sizeof(query) - 1)) {
        failed_decode = 1;
        *out = (FsStringResult){NULL, "AllocationFailureError"};
        return;
    }
    __real_opal_std_bytes_decode_utf8_chunked(out, bytes, poll);
}

ssize_t __wrap_send(int fd, const void *data, size_t size, int flags) {
    if (lost_reply) return __real_send(fd, data, size, flags);
    assert(opal_current_task->deadline_owner);
    if (sent_prefix == 2) {
        lost_reply = 1;
        errno = EPIPE;
        return -1;
    }
    assert(size == strlen("OK CREATE\n") - sent_prefix);
    ssize_t n = __real_send(fd, data, 2 - sent_prefix, flags);
    if (n > 0) sent_prefix += (unsigned)n;
    return n;
}

ssize_t __wrap_recv(int fd, void *data, size_t size, int flags) {
    assert(opal_current_task->deadline_owner);
    int64_t deadline = opal_current_task->expires_at;
    OpalDeadline *owner = opal_async_frame(opal_current_task->deadline_owner);
    OpalAsyncTimer *alarm = opal_async_frame(owner->alarm);
    if (size == 4) {
        if (stalled_deadline) assert(opal_queue_now(opal_running_queue) >= stalled_deadline);
        header_deadline = deadline;
        header_alarm = alarm->order;
    }
    if (size == 4095 || size == 4094) {
        assert(header_deadline == deadline && header_alarm == alarm->order);
        assert(owner->duration == 5000);
        if (size == 4095) stalled_deadline = deadline;
        else if (!pending_shutdown) {
            pending_shutdown = 1;
            assert(raise(SIGINT) == 0);
        }
    }
    /* Force short reads even when loopback coalesces the entire request. */
    return __real_recv(fd, data, size > 2 ? 2 : size, flags);
}

__attribute__((destructor)) static void check_mutations(void) {
    assert(lost_reply && failed_decode && stalled_deadline && pending_shutdown);
    fputs("mutation transport audit passed\n", stderr);
}
