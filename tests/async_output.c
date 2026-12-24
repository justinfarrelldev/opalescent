/* Single translation unit test with actual coordinator, scheduler and RC.
 * A filled pipe is the barrier: progress cannot depend on consumer speed. */
#include <assert.h>
#include <fcntl.h>
#include <unistd.h>
#include <string.h>
#include <errno.h>

static int sink[2];
static OpalAsyncTask *pause_task;
static OpalAsyncTask *first;
static OpalAsyncTask *second;
static OpalAsyncTask *revoked;
static OpalAsyncQueue q;
static size_t filled;
static int progressed;

static int32_t consumer(void *frame) {
    (void)frame;
    if (pause_task->state != OPAL_COMPLETE) {
        ++q.virtual_ms;
        return OPAL_ASYNC_YIELD;
    }
    assert(first->state == OPAL_WAITING && second->state == OPAL_WAITING);
    assert(revoked->state == OPAL_WAITING && q.output->active == first);
    assert(q.virtual_ms >= 3);
    /* A synchronous opener cannot wait on the reader that is executing
     * this turn. Reject before touching the host or changing any epoch. */
    uint64_t epoch = OPAL_TERMINAL_LEASE_EPOCH;
    assert(!setenv("OPAL_TERMINAL_FAKE_BACKEND", "1", 1));
    assert(terminal_session_open_sync(NULL).error);
    assert(!unsetenv("OPAL_TERMINAL_FAKE_BACKEND"));
    assert(OPAL_TERMINAL_STATE == OPAL_TERMINAL_FREE && OPAL_TERMINAL_LEASE_EPOCH == epoch);
    /* Revoke only the queued explicit writer. The admitted packet and
     * the earlier implicit write still belong to the current epoch. */
    OpalOutputFrame *waiting = opal_async_frame(revoked);
    ++waiting->writer->lease_epoch;
    char buf[4096];
    while (filled) {
        ssize_t n = read(sink[0], buf, sizeof(buf));
        assert(n > 0 && (size_t)n <= filled);
        filled -= (size_t)n;
    }
    progressed = 1;
    return OPAL_ASYNC_DONE;
}

static const char *finish_output(OpalAsyncTask *task) {
    OpalAsyncVoidResult *result = opal_async_take(task);
    const char *error = result->error;
    opal_async_release(task);
    return error;
}

int main(void) {
    assert(pipe(sink) == 0);
    assert(fcntl(sink[1], F_SETFL, O_NONBLOCK) == 0);
    char data[4096] = {0};
    while (write(sink[1], data, sizeof(data)) == sizeof(data)) filled += sizeof(data);
    assert(filled && errno == EAGAIN);
    assert(fcntl(sink[1], F_SETFL, 0) == 0);
    assert(dup2(sink[1], STDOUT_FILENO) == STDOUT_FILENO);
    close(sink[1]);
    q.virtual_time = 1;
    char mutable[] = "one";
    first = opal_async_println_async(mutable);
    mutable[0] = 'X';
    second = opal_async_print_text_async("two");
    OpalStdoutWriter *writer = opal_stdout_writer_new();
    assert(writer);
    revoked = opal_async_writer_write_async(writer, "must not leak");
    opal_rc_dec(writer);
    pause_task = opal_async_sleep_ms(3);
    OpalAsyncTask *reader = opal_async_new(1, consumer);
    opal_async_schedule(&q, first);
    opal_async_schedule(&q, second);
    opal_async_schedule(&q, revoked);
    opal_async_schedule(&q, pause_task);
    opal_async_schedule(&q, reader);
    opal_async_drain(&q);
    assert(progressed && !finish_output(first) && !finish_output(second));
    const char *error = finish_output(revoked);
    assert(error && !strcmp(error, "SinkClosedError"));
    assert(!finish_output(pause_task));
    opal_async_release(reader);
    assert(read(sink[0], data, 7) == 7 && !memcmp(data, "one\ntwo", 7));
    OpalAsyncTask *stale = opal_async_print_text_async("never");
    ++OPAL_TERMINAL_LEASE_EPOCH;
    opal_async_run(stale);
    assert(!strcmp(finish_output(stale), "SinkClosedError"));
    close(sink[0]);
    OpalAsyncTask *closed = opal_async_println_async("closed");
    opal_async_run(closed);
    assert(!strcmp(finish_output(closed), "SinkClosedError"));
    closed = opal_async_println_async("closed again");
    opal_async_run(closed);
    assert(!strcmp(finish_output(closed), "SinkClosedError"));
    assert(pipe(sink) == 0);
    assert(dup2(sink[1], STDOUT_FILENO) == STDOUT_FILENO);
    close(sink[1]);
    OpalAsyncTask *fresh = opal_async_println_async("fresh");
    opal_async_run(fresh);
    assert(!finish_output(fresh));
    assert(read(sink[0], data, sizeof(data)) == 6 && !memcmp(data, "fresh\n", 6));
    close(sink[0]);
    return 0;
}
