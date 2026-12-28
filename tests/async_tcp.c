/* Real loopback only. The ephemeral socket stays bound across discovery,
 * rejection of a duplicate bind, independent accepts and listener shutdown. */
#include "../runtime/opal_portability.h"
#include <assert.h>
#include <unistd.h>
#include <arpa/inet.h>
#include <sys/socket.h>
#include "../runtime/opal_error.c"
#include "../runtime/opal_async.c"
#include "../runtime/opal_bytes.c"
#include "../runtime/opal_async_tcp.h"

/* Close really retires the descriptor, but reports a deferred I/O error. */
static int fail_close_fd = -1;
int __real_close(int);
int __wrap_close(int fd) {
    int status = __real_close(fd);
    if (fd >= 0 && fd == fail_close_fd) {
        assert(!status);
        fail_close_fd = -1;
        errno = EIO;
        return -1;
    }
    return status;
}

static int fail_handle;
static int fail_connect_poll, failed_fd;
int __real_poll(struct pollfd *, nfds_t, int);
int __wrap_poll(struct pollfd *fds, nfds_t count, int timeout) {
    if (fail_connect_poll && count == 1 && fds[0].events == POLLOUT) {
        fail_connect_poll = 0;
        failed_fd = fds[0].fd;
        errno = ENOMEM;
        return -1;
    }
    return __real_poll(fds, count, timeout);
}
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
    if (stop_accepting) {
        /* This real listener is the only pending operation. */
        char report[512];
        opal_snapshot_format(report, sizeof(report), &queue, pending);
        assert(strstr(report, "ready=0 timers=0 registrations=1"));
        assert(strstr(report, "waiting for external event") && !strstr(report, "wait cycle"));
        puts("TCP snapshot: idle listener waits for an external event without a cycle");
    }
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

/* Force genuine short sends and a subsequent would-block boundary. */
static int sends, stall, split_suffix;
ssize_t __real_send(int, const void *, size_t, int);
static int fail_request_head, fail_rejection;
ssize_t __real_recv(int, void *, size_t, int);
ssize_t __wrap_recv(int fd, void *data, size_t size, int flags) {
    if (fail_request_head) {
        fail_request_head = 0;
        errno = ECONNRESET;
        return -1;
    }
    return __real_recv(fd, data, size, flags);
}

ssize_t __wrap_send(int fd, const void *data, size_t size, int flags) {
    if (fail_rejection) {
        assert(size >= 12 && !memcmp(data, "HTTP/1.1 400", 12));
        fail_rejection = 0;
        errno = EPIPE;
        return -1;
    }
    if (++sends == 2 && stall) {
        errno = EAGAIN;
        return -1;
    }
    if (split_suffix) {
        assert(size == 2 && !memcmp(data, "\r\n", 2));
        split_suffix = 0;
        size = 1;
    }
    return __real_send(fd, data, size > 2 ? 2 : size, flags);
}

static OpalAsyncTask *ack(OpalTcpHandle *peer) {
    OpalBytes *bytes = opal_bytes_try_storage(5, 1);
    memcpy(bytes->data, "OK 1\n", 5);
    OpalAsyncTask *task = opal_std_tcp_write_all(peer, bytes);
    opal_rc_dec(bytes);
    return task;
}

static void exchange(OpalTcpHandle *peer, int client) {
    complete(opal_std_tcp_read_bytes(peer, 0), "InvalidTcpReadSizeError");
    complete(opal_std_tcp_read_bytes(peer, INT32_MAX), "InvalidTcpReadSizeError");
    opal_async_drop_cold(ack(peer));
    assert(!sends && !peer->active);
    assert(write(client, "a\0b", 3) == 3 && !shutdown(client, SHUT_WR));
    OpalBytes *part = complete(opal_std_tcp_read_bytes(peer, 2), NULL);
    assert(part->length == 2 && !memcmp(part->data, "a\0", 2));
    opal_rc_dec(part);
    part = complete(opal_std_tcp_read_bytes(peer, 4096), NULL);
    assert(part->length == 1 && part->data[0] == 'b');
    opal_rc_dec(part);
    part = complete(opal_std_tcp_read_bytes(peer, 1), NULL);
    assert(!part->length);
    opal_rc_dec(part);
    stall = 1;
    complete(ack(peer), NULL);
    char buffer[5];
    assert(sends == 4 && recv(client, buffer, 5, MSG_WAITALL) == 5 && !memcmp(buffer, "OK 1\n", 5));
}

static void interrupted(OpalTcpHandle *peer, int client) {
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    for (int writing = 0; writing <= 1; ++writing) {
        sends = 0;
        OpalAsyncTask *task = writing ? ack(peer) : opal_std_tcp_read_bytes(peer, 16);
        opal_async_schedule(&queue, task);
        opal_current_task = opal_async_take_ready(&queue);
        if (writing) {
            assert(opal_async_dispatch(task) == OPAL_ASYNC_YIELD);
            opal_async_schedule(&queue, task);
            opal_current_task = opal_async_take_ready(&queue);
        }
        assert(opal_async_dispatch(task) == OPAL_ASYNC_IO_WAIT);
        OpalAsyncTask *conflict = ack(peer);
        opal_async_schedule(&queue, conflict);
        opal_current_task = opal_async_take_ready(&queue);
        assert(opal_async_dispatch(conflict) == OPAL_ASYNC_DONE);
        opal_async_complete(&queue, conflict);
        opal_current_task = NULL;
        OpalAsyncVoidResult *busy = opal_async_take(conflict);
        assert(!strcmp(busy->error, "TcpBusyError") && peer->active == task);
        opal_async_release(conflict);
        opal_async_request_stop(task);
        opal_async_drain(&queue);
        assert(task->cancelled && !peer->active && !queue.io);
        opal_async_release(task);
        if (!writing) assert(peer->fd >= 0);
    }
    opal_running_queue = NULL;
    assert(peer->fd < 0);
    char buffer[5];
    assert(recv(client, buffer, 5, MSG_WAITALL) == 2 && !memcmp(buffer, "OK", 2));
    complete(ack(peer), "TcpWriteError");
}

#include "async_tcp_frames.h"
#include "async_tcp_each.h"

/* A backend failure observed before shutdown is not an intentional EOF. */
static void failed_accept_before_stop(void) {
    OpalTcpHandle *listener = complete(opal_async_listen_tcp("127.0.0.1:0"), NULL);
    OpalAsyncQueue q = {0};
    OpalAsyncTask *pull = opal_std_tcp_accept(listener);
    opal_running_queue = &q;
    opal_async_schedule(&q, pull);
    opal_current_task = opal_async_take_ready(&q);
    assert(opal_async_dispatch(pull) == OPAL_ASYNC_IO_WAIT);
    opal_current_task = NULL;
    q.io->descriptors[0].revents = POLLERR;
    opal_io_wake(&q, 0, OPAL_EVENT_COMPLETED);
    assert(!opal_std_tcp_stop_accepting(listener));
    opal_async_drain(&q);
    OpalAsyncVoidResult *result = opal_async_take(pull);
    assert(result->error && !strcmp(result->error, "TcpAcceptError"));
    opal_async_release(pull);
    opal_running_queue = NULL;
    opal_rc_dec(listener);
}

/* A stop interrupts idle requests, not a reply already being sent. */
static void stop_admission(void) {
    OpalTcpHandle *listener = complete(opal_async_listen_tcp("127.0.0.1:0"), NULL);
    int clients[3];
    OpalTcpHandle *peers[3];
    for (int i = 0; i < 3; ++i) {
        clients[i] = dial(listener->address);
        peers[i] = complete(opal_std_tcp_accept(listener), NULL);
    }
    assert(write(clients[0], "\0\0", 2) == 2);
    OpalAsyncTask *tasks[] = {opal_std_tcp_read_frame(peers[0], 16),
        opal_std_tcp_read_bytes(peers[1], 64), ack(peers[2]), opal_std_tcp_accept(listener)};
    OpalAsyncQueue q = {0};
    opal_running_queue = &q;
    sends = 0;
    stall = 1;
    for (int i = 0; i < 4; ++i) {
        OpalAsyncTask *task = tasks[i];
        opal_async_schedule(&q, task);
        opal_current_task = opal_async_take_ready(&q);
        if (i == 0 || i == 2) {
            assert(opal_async_dispatch(task) == OPAL_ASYNC_YIELD);
            opal_async_schedule(&q, task);
            opal_current_task = opal_async_take_ready(&q);
        }
        assert(opal_async_dispatch(task) == OPAL_ASYNC_IO_WAIT);
    }
    opal_current_task = NULL;
    assert(q.io->count == 4);
    assert(!opal_std_tcp_stop_accepting(listener));
    assert(!opal_std_tcp_stop_accepting(listener));
    assert(q.io->count == 1 && q.io->descriptors[0].fd == peers[2]->fd);
    opal_async_drain(&q);
    opal_running_queue = NULL;
    for (int i = 0; i < 4; ++i) {
        OpalAsyncVoidResult *result = opal_async_take(tasks[i]);
        assert(!tasks[i]->cancelled && !result->error);
        if (i < 2) {
            assert(result->value && !((OpalBytes *)result->value)->length);
            opal_rc_dec(result->value);
        } else assert(!result->value);
        opal_async_release(tasks[i]);
    }
    char reply[5];
    assert(recv(clients[2], reply, sizeof(reply), MSG_WAITALL) == 5 && !memcmp(reply, "OK 1\n", 5));
    assert(write(clients[2], "late", 4) == 4);
    opal_rc_dec(listener);
    OpalBytes *late = complete(opal_std_tcp_read_bytes(peers[2], 64), NULL);
    assert(late && !late->length);
    opal_rc_dec(late);
    for (int i = 0; i < 3; ++i) {
        opal_rc_dec(peers[i]);
        close(clients[i]);
    }
    sends = stall = 0;
}

#include "async_http_exchange.h"
#include "async_http_respond.h"
#include "async_http_dispatch.h"

static void interrupt_script(void) {
    const char address[] = "127.0.0.1:8001";
    OpalBytes *body = opal_bytes_try_storage(1, 1);
    *body->data = 'x';
    script_connect(address, body);
    OpalAsyncQueue queue = {.virtual_time = 1};
    opal_running_queue = &queue;
    scripted_peer("bad:0", body, 1, 0);
    for (int client = 0; client < 2; ++client) {
        OpalAsyncTask *invalid = client ? opal_async_connect_tcp("bad:0") : opal_async_listen_tcp("bad:0");
        opal_async_schedule(&queue, invalid);
        opal_async_drain(&queue);
        OpalAsyncVoidResult *result = opal_async_take(invalid);
        assert(!result->value && !strcmp(result->error, "InvalidTcpAddressError"));
        assert(!connection_attempts("bad:0") && !pending_connections());
        opal_async_release(invalid);
    }
    OpalAsyncTask *dialing = opal_async_connect_tcp(address);
    opal_async_schedule(&queue, dialing);
    opal_async_drain(&queue);
    OpalTcpHandle *handle = ((OpalAsyncVoidResult *)opal_async_take(dialing))->value;
    opal_async_release(dialing);
    assert(handle && pending_connections() == 1);
    OpalAsyncTask *task = opal_std_tcp_write_frame(handle, body, 1);
    opal_async_schedule(&queue, task);
    opal_current_task = opal_async_take_ready(&queue);
    assert(opal_async_dispatch(task) == OPAL_ASYNC_YIELD);
    assert(handle->script->sent == 4);
    opal_current_task = NULL;
    opal_async_schedule(&queue, task);
    opal_async_request_stop(task);
    opal_async_drain(&queue);
    assert(task->cancelled && !pending_connections() && !handle->script);
    opal_async_release(task);
    opal_running_queue = NULL;
    complete(opal_std_tcp_write_all(handle, body), "TcpWriteError");
    assert(!strcmp(opal_testing_tcp_verify(), "unmet scripted TCP request"));
    opal_rc_dec(body);
    assert(!__opal_using_cleanup_tcp_close(handle));
}

int main(void) {
    interrupt_script();
    http_reject();
    http_dispatch(0);
    http_dispatch(1);
    server_response(0);
    server_response(1);
    server_response(2);
    for (int mode = 0; mode < 6; ++mode) streamed_response(mode);
    exchange_reads();
    failed_accept_before_stop();
    stop_admission();
    close_order();
    stop_accepted_peer();
    concurrent_peers(0);
    concurrent_peers(1);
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
    framed_exchange(listener, address);
    opal_async_drop_cold(opal_std_tcp_accept(listener));
    interrupt_accept(listener, 0);
    opal_async_drop_cold(opal_async_connect_tcp(address));
#if defined(__linux__)
    /* A backend error is not proof of connection, even with SO_ERROR=0. */
    fail_connect_poll = 1;
    complete(opal_async_connect_tcp(address), "TcpConnectError");
    assert(!fail_connect_poll && fcntl(failed_fd, F_GETFD) < 0 && errno == EBADF);
    opal_rc_dec(complete(opal_std_tcp_accept(listener), NULL));
    /* Stop between EINPROGRESS and the first readiness sweep. */
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *pending = opal_async_connect_tcp(address);
    opal_running_queue = &queue;
    opal_async_schedule(&queue, pending);
    opal_current_task = opal_async_take_ready(&queue);
    assert(opal_async_dispatch(pending) == OPAL_ASYNC_IO_WAIT);
    int connecting = ((OpalTcpOperation *)opal_async_frame(pending))->connecting_fd;
    check_fd(connecting);
    opal_current_task = NULL;
    opal_async_request_stop(pending);
    opal_async_drain(&queue);
    assert(pending->cancelled && !queue.io);
    assert(fcntl(connecting, F_GETFD) < 0 && errno == EBADF);
    opal_async_release(pending);
    opal_running_queue = NULL;
    opal_rc_dec(complete(opal_std_tcp_accept(listener), NULL));
#endif
    OpalTcpHandle *connected = complete(opal_async_connect_tcp(address), NULL);
    check_fd(connected->fd);
    OpalTcpHandle *accepted = complete(opal_std_tcp_accept(listener), NULL);
    complete(ack(connected), NULL);
    sends = 0;
    OpalBytes *message = complete(opal_std_tcp_read_bytes(accepted, 2), NULL);
    assert(message->length == 2 && !memcmp(message->data, "OK", 2));
    opal_rc_dec(message);
    opal_rc_dec(connected);
    opal_rc_dec(accepted);
    fail_handle = 1;
    complete(opal_async_connect_tcp(address), "AllocationFailureError");
    assert(!fail_handle);
    accepted = complete(opal_std_tcp_accept(listener), NULL);
    message = complete(opal_std_tcp_read_bytes(accepted, 1), NULL);
    assert(!message->length);
    opal_rc_dec(message);
    opal_rc_dec(accepted);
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
        int fd = peer->fd;
        if (!i) exchange(peer, client);
        else {
            interrupt_accept(listener, 1);
            assert(!opal_std_tcp_close(listener));
            complete(opal_std_tcp_accept(listener), NULL);
            interrupted(peer, client);
        }
        opal_rc_dec(peer);
        assert(fcntl(fd, F_GETFD) < 0 && errno == EBADF);
        close(client);
    }
    complete(opal_async_connect_tcp(address), "TcpConnectError");
    opal_string_release(address);
    opal_rc_dec(listener);
    return 0;
}
