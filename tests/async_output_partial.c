/* Force repeated short writes and EAGAIN without relying on a sleep. Keep
 * the pipe open until completion so premature success cannot hide lost bytes. */
#include <assert.h>
#include <fcntl.h>
#include <unistd.h>

static int sink[2];
static OpalAsyncTask *writer;
static char payload[1024 * 1024 + 1];
static size_t offset;

static int32_t read_chunk(void *frame) {
    (void)frame;
    char chunk[1831];
    ssize_t n = read(sink[0], chunk, sizeof(chunk));
    if (n < 0) {
        assert(errno == EAGAIN && writer->state != OPAL_COMPLETE);
        return OPAL_ASYNC_YIELD;
    }
    assert(n > 0 && offset + (size_t)n < sizeof(payload));
    assert(!memcmp(payload + offset, chunk, (size_t)n));
    offset += (size_t)n;
    return offset == sizeof(payload) - 1 ? OPAL_ASYNC_DONE : OPAL_ASYNC_YIELD;
}

int main(void) {
    assert(pipe(sink) == 0);
    assert(fcntl(sink[0], F_SETFL, O_NONBLOCK) == 0);
    assert(fcntl(sink[1], F_SETFL, O_NONBLOCK) == 0);
    assert(dup2(sink[1], STDOUT_FILENO) == STDOUT_FILENO);
    close(sink[1]);
    for (size_t i = 0; i < sizeof(payload) - 1; i++) payload[i] = (char)('!' + i % 83);
    OpalAsyncQueue queue = {0};
    writer = opal_async_print_text_async(payload);
    OpalAsyncTask *reader = opal_async_new(1, read_chunk);
    opal_async_schedule(&queue, writer);
    opal_async_schedule(&queue, reader);
    opal_async_drain(&queue);
    OpalAsyncVoidResult *result = opal_async_take(writer);
    assert(!result->error && offset == sizeof(payload) - 1);
    assert(fcntl(STDOUT_FILENO, F_GETFL) & O_NONBLOCK);
    char extra;
    assert(read(sink[0], &extra, 1) < 0 && errno == EAGAIN);
    opal_async_release(writer);
    opal_async_release(reader);
    close(sink[0]);
    return 0;
}
