/* Real loopback only. The ephemeral socket stays bound across discovery,
 * rejection of a duplicate bind, independent accepts and listener shutdown. */
#include "../runtime/opal_portability.h"
#include <assert.h>
#include <unistd.h>
#include <arpa/inet.h>
#include <sys/socket.h>
#include "../runtime/opal_async.c"
#include "../runtime/opal_rc.h"
#include "../runtime/opal_async_tcp.h"

static int fail_handle;
void *__real_opal_rc_alloc(size_t, void (*)(void *, void ***, size_t *, size_t *));
void *__wrap_opal_rc_alloc(size_t bytes, void (*drop)(void *, void ***, size_t *, size_t *)) {
    if (fail_handle && drop == opal_tcp_drop) {
        fail_handle = 0;
        return NULL;
    }
    return __real_opal_rc_alloc(bytes, drop);
}

static void *complete(OpalAsyncTask *operation, const char *error) {
    opal_async_run(operation);
    OpalAsyncVoidResult result = *(OpalAsyncVoidResult *)opal_async_take(operation);
    assert(error ? result.error && !strcmp(result.error, error) : !result.error);
    if (error) assert(!result.value);
    opal_async_release(operation);
    return result.value;
}

static int dial(const char *address) {
    int client = socket(AF_INET, SOCK_STREAM, 0);
    assert(client >= 0 && !strncmp(address, "127.0.0.1:", 10));
    int port = atoi(address + 10);
    assert(port > 0 && port <= 65535);
    struct sockaddr_in peer = {.sin_family = AF_INET, .sin_port = htons((uint16_t)port)};
    peer.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    assert(!connect(client, (struct sockaddr *)&peer, sizeof(peer)));
    return client;
}

static void check_fd(int fd) {
    assert(fcntl(fd, F_GETFD) & FD_CLOEXEC);
    assert(fcntl(fd, F_GETFL) & O_NONBLOCK);
}

static void interrupt_accept(OpalTcpHandle *listener, int stop_accepting) {
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *pending = opal_std_tcp_accept(listener);
    opal_running_queue = &queue;
    opal_async_schedule(&queue, pending);
    opal_current_task = opal_async_take_ready(&queue);
    assert(opal_async_dispatch(pending) == OPAL_ASYNC_IO_WAIT);
    OpalAsyncTicket ticket = pending->registration;
    opal_current_task = NULL;
    if (stop_accepting) assert(!opal_std_tcp_close(listener));
    else opal_async_request_stop(pending);
    assert(!opal_async_lookup(&queue, ticket));
    opal_async_drain(&queue);
    assert(!listener->active && !queue.io);
    if (stop_accepting) {
        OpalAsyncVoidResult *result = opal_async_take(pending);
        assert(!result->value && !result->error && !pending->cancelled);
    } else assert(pending->cancelled);
    opal_async_release(pending);
    opal_running_queue = NULL;
}

int main(void) {
    const char *local = "127.0.0.1:0";
    OpalAsyncTask *offline = opal_async_listen_tcp(local);
    opal_async_run_virtual(offline);
    OpalAsyncVoidResult *denied = opal_async_take(offline);
    assert(!denied->value && !strcmp(denied->error, "TcpUnavailableError"));
    opal_async_release(offline);
    const char *invalid[] = {"", "127.0.0.1:-1", "127.0.0.1:65536", "127.0.0.1:1x", "127.0.0.1:", "bad:0"};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(*invalid); ++i)
        complete(opal_async_listen_tcp(invalid[i]), "InvalidTcpAddressError");
    fail_handle = 1;
    complete(opal_async_listen_tcp(local), "AllocationFailureError");
    assert(!fail_handle);
    OpalTcpHandle *listener = complete(opal_async_listen_tcp(local), NULL);
    check_fd(listener->fd);
    char *address = opal_std_tcp_bound_address(listener);
    complete(opal_async_listen_tcp(address), "TcpBindError");
    opal_async_drop_cold(opal_std_tcp_accept(listener));
    interrupt_accept(listener, 0);
    int rejected = dial(address);
    fail_handle = 1;
    complete(opal_std_tcp_accept(listener), "AllocationFailureError");
    char eof;
    assert(!fail_handle && !read(rejected, &eof, 1));
    close(rejected);
    for (int i = 0; i < 2; ++i) {
        int client = dial(address);
        OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
        check_fd(peer->fd);
        if (i) {
            interrupt_accept(listener, 1);
            assert(!opal_std_tcp_close(listener));
            complete(opal_std_tcp_accept(listener), NULL);
            assert(write(peer->fd, "x", 1) == 1);
            char byte;
            assert(read(client, &byte, 1) == 1 && byte == 'x');
        }
        int fd = peer->fd;
        opal_rc_dec(peer);
        assert(fcntl(fd, F_GETFD) < 0 && errno == EBADF);
        close(client);
    }
    opal_string_release(address);
    opal_rc_dec(listener);
    return 0;
}
