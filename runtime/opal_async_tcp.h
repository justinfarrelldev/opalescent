/* Local, nonblocking TCP. A lexical handle owns one descriptor; a pending
 * operation retains the wrapper, never a second copy of close authority. */
#ifndef OPAL_ASYNC_TCP_H
#define OPAL_ASYNC_TCP_H
#if !OPAL_WINDOWS
#include <arpa/inet.h>
#include <sys/socket.h>
#include <unistd.h>

char *opal_string_alloc(uint64_t);
char *opal_string_retain(char *);
void opal_string_release(char *);
void opal_string_drop_child(char *, void ***, size_t *, size_t *);

enum { OPAL_TCP_ADDRESS = 64, OPAL_TCP_BACKLOG = 64 };
#ifdef OPAL_VIRTUAL_TEST_REPLAY
#include "opal_testing_tcp.h"
#endif
typedef struct OpalTcpHandle OpalTcpHandle;
struct OpalTcpHandle {
    int fd;
    char *address;
    OpalAsyncTask *active;
    const char *deferred_close;
    /* Accepted peers retain their listener, never the reverse. The weak
     * intrusive list is executor-local and bounded by the readiness cap. */
    OpalTcpHandle *listener, *previous, *next, *peers;
    size_t clients;
    int stopped;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    OpalScriptPeer *script;
#endif
};

/* A dispatched request body belongs to an existing handler, not the
 * next admission. Only OPAL_TCP_READ is woken by listener shutdown. */
typedef enum { OPAL_TCP_ACCEPT, OPAL_TCP_READ, OPAL_TCP_WRITE, OPAL_HTTP_BODY_READ } OpalTcpKind;

typedef struct {
    OpalIoWait wait;
    OpalTcpKind kind;
    OpalAsyncVoidResult result;
    OpalTcpHandle *handle;
    OpalBytes *bytes;
    /* Body progress and prefix progress are separate: either one commits
     * this peer to the current frame, even before the first body byte. */
    size_t written;
    uint32_t prefix;
    size_t prefix_used;
    int framed;
    int32_t maximum;
    int connecting_fd;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    OpalAsyncTask *stall;
#endif
    char address[OPAL_TCP_ADDRESS];
} OpalTcpOperation;

/* Invalidate before close (including EINTR). Never retry a possibly reused
 * descriptor. A stopped listener wakes a parked pull with normal EOF. */
const char *opal_std_tcp_close(OpalTcpHandle *handle) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (handle->script) {
        if (handle->script->active <= 0) abort();
        --handle->script->active;
        handle->script = NULL;
    }
#endif
    int fd = handle->fd;
    if (fd < 0) {
        const char *failure = handle->deferred_close;
        handle->deferred_close = NULL;
        return failure;
    }
    handle->fd = -1;
    OpalAsyncTask *task = handle->active;
    if (task && task->wait_queue) {
        OpalAsyncQueue *q = task->wait_queue;
        if (q != opal_running_queue) abort();
        opal_io_cancel(q, task);
    }
    return close(fd) == 0 ? NULL : "TcpCloseError";
}

/* No application callbacks or scheduler turns occur between sealing the
 * listener and disarming its parked readers. A write may still carry a
 * reply for work admitted before this turn, so leave POLLOUT intact. */
const char *opal_std_tcp_stop_accepting(OpalTcpHandle *listener) {
    if (!listener->address) abort();
    if (listener->stopped) return NULL;
    listener->stopped = 1;
    const char *error = opal_std_tcp_close(listener);
    for (OpalTcpHandle *peer = listener->peers; peer; peer = peer->next) {
        OpalAsyncTask *task = peer->active;
        if (!task) continue;
        OpalTcpOperation *op = opal_async_frame(task);
        if (op->kind != OPAL_TCP_READ) continue;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
        if (op->stall) opal_async_request_stop(op->stall);
#endif
        if (!task->wait_queue) continue;
        if (task->wait_queue != opal_running_queue) abort();
        opal_io_cancel(opal_running_queue, task);
    }
    return error;
}

/* Partial progress makes the socket unusable immediately. Leave any
 * close failure for the lexical owner rather than replacing the I/O
 * result or turning cancellation into a checked transport failure. */
static void opal_tcp_retire_partial(OpalTcpHandle *handle) {
    /* A scripted peer has no descriptor but has the same retirement
     * obligation. Do not consume an earlier deferred close failure. */
    if (!handle->deferred_close) handle->deferred_close = opal_std_tcp_close(handle);
}

/* The cleanup scaffold consumes the lexical share. Pending operations
 * retain their own wrapper share but cannot use the invalidated descriptor. */
const char *__opal_using_cleanup_tcp_close(OpalTcpHandle *handle) {
    const char *error = opal_std_tcp_close(handle);
    opal_rc_dec(handle);
    return error;
}

static void opal_tcp_drop(void *data, void ***stack, size_t *count, size_t *capacity) {
    OpalTcpHandle *handle = data;
    if (handle->active || handle->clients || handle->peers) abort();
    (void)opal_std_tcp_close(handle);
    OpalTcpHandle *listener = handle->listener;
    if (listener) {
        if (handle->previous) handle->previous->next = handle->next;
        else listener->peers = handle->next;
        if (handle->next) handle->next->previous = handle->previous;
        --listener->clients;
        opal_rc_drop_child(listener, stack, count, capacity);
    }
    if (handle->address) opal_string_drop_child(handle->address, stack, count, capacity);
}

char *opal_std_tcp_bound_address(OpalTcpHandle *listener) {
    return opal_string_retain(listener->address);
}

static int opal_tcp_configure(int fd) {
    int flags = fcntl(fd, F_GETFL);
    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) || fcntl(fd, F_SETFD, FD_CLOEXEC)) return 0;
#ifdef SO_NOSIGPIPE
    int yes = 1;
    if (setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, sizeof(yes))) return 0;
#endif
    return 1;
}

/* Adopt on success only. All rollback paths leave the fd with the caller. */
static const char *opal_tcp_adopt(OpalTcpOperation *op, int fd, const char *address) {
    char *text = NULL;
    if (address) {
        size_t size = strlen(address) + 1;
        text = opal_string_alloc(size);
        if (!text) return "AllocationFailureError";
        memcpy(text, address, size);
    }
    OpalTcpHandle *handle = opal_rc_alloc(sizeof(*handle), opal_tcp_drop);
    if (!handle) {
        opal_string_release(text);
        return "AllocationFailureError";
    }
    *handle = (OpalTcpHandle){.fd = fd, .address = text};
    op->result.value = handle;
    return NULL;
}

static const char *opal_tcp_address(OpalTcpOperation *op, struct sockaddr_in *endpoint, int client) {
    const char *port = strchr(op->address, ':');
    if (!port || !port[1]) return "InvalidTcpAddressError";
    char host[INET_ADDRSTRLEN];
    size_t length = (size_t)(port - op->address);
    if (length >= sizeof(host)) return "InvalidTcpAddressError";
    memcpy(host, op->address, length);
    host[length] = '\0';
    ++port;
    unsigned number = 0;
    for (; *port; ++port) {
        if (*port < '0' || *port > '9') return "InvalidTcpAddressError";
        number = number * 10 + (unsigned)(*port - '0');
        if (number > UINT16_MAX) return "InvalidTcpAddressError";
    }
    if (client && !number) return "InvalidTcpAddressError";
    *endpoint = (struct sockaddr_in){.sin_family = AF_INET, .sin_port = htons((uint16_t)number)};
    if (inet_pton(AF_INET, host, &endpoint->sin_addr) != 1) return "InvalidTcpAddressError";
    return NULL;
}

static int opal_tcp_socket(void) {
#ifdef SOCK_CLOEXEC
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
#else
    int fd = socket(AF_INET, SOCK_STREAM, 0);
#endif
    if (fd >= 0 && !opal_tcp_configure(fd)) {
        close(fd);
        return -1;
    }
    return fd;
}

static const char *opal_tcp_bind(OpalTcpOperation *op) {
    struct sockaddr_in local;
    const char *invalid = opal_tcp_address(op, &local, 0);
    if (invalid) return invalid;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (opal_running_queue->virtual_time && opal_script_count) {
        OpalScriptPeer *script = opal_script_find(op->address);
        if (!script || !script->window || script->active || script->attempts) {
            opal_script_failure = "unexpected scripted TCP listener";
            return "TcpUnavailableError";
        }
        const char *failure = opal_tcp_adopt(op, -1, op->address);
        if (!failure) {
            ((OpalTcpHandle *)op->result.value)->script = script;
            ++script->active;
        }
        return failure;
    }
#endif
    if (opal_running_queue->virtual_time) return "TcpUnavailableError";
    int fd = opal_tcp_socket();
    if (fd < 0) return "TcpBindError";
    const char *error = "TcpBindError";
    socklen_t length = sizeof(local);
    if (!bind(fd, (struct sockaddr *)&local, length) &&
        !listen(fd, OPAL_TCP_BACKLOG) && !getsockname(fd, (struct sockaddr *)&local, &length)) {
        char address[OPAL_TCP_ADDRESS];
        int size = snprintf(address, sizeof(address), "%.*s:%u", (int)strcspn(op->address, ":"),
                            op->address, (unsigned)ntohs(local.sin_port));
        if (size > 0 && (size_t)size < sizeof(address)) error = opal_tcp_adopt(op, fd, address);
    }
    if (error) close(fd);
    return error;
}

static int32_t opal_tcp_listen_step(void *data) {
    OpalTcpOperation *op = data;
    op->result.error = opal_tcp_bind(op);
    opal_async_publish(data, &op->result);
    return OPAL_ASYNC_DONE;
}

/* The pending descriptor belongs solely to this frame until adoption.
 * Writable readiness means completion, not success: inspect SO_ERROR. */
static int32_t opal_tcp_connect_step(void *data) {
    OpalTcpOperation *op = data;
    int fd = op->connecting_fd;
    if (opal_async_cancel_requested()) {
        if (fd >= 0) close(fd);
        op->connecting_fd = -1;
        return OPAL_ASYNC_CANCELLED;
    }
    struct sockaddr_in remote;
    if (fd == -1) {
        op->result.error = opal_tcp_address(op, &remote, 1);
        if (op->result.error) {
            opal_async_publish(data, &op->result);
            return OPAL_ASYNC_DONE;
        }
    }
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (opal_running_queue->virtual_time && opal_script_count) {
        OpalScriptPeer *script = opal_script_find(op->address);
        if (!script || script->active || script->attempts++) {
            opal_script_failure = "unexpected scripted TCP connection";
            op->result.error = "TcpUnavailableError";
        } else {
            op->result.error = opal_tcp_adopt(op, -1, NULL);
            if (!op->result.error) {
                ((OpalTcpHandle *)op->result.value)->script = script;
                script->active = 1;
            }
        }
        opal_async_publish(data, &op->result);
        return OPAL_ASYNC_DONE;
    }
#endif
    const char *error = "TcpConnectError";
    if (fd == -1) {
        error = opal_running_queue->virtual_time ? "TcpUnavailableError" : NULL;
        if (!error) {
            fd = opal_tcp_socket();
            if (fd < 0) error = "TcpConnectError";
            else if (connect(fd, (struct sockaddr *)&remote, sizeof(remote))) {
                error = "TcpConnectError";
                if (errno == EINPROGRESS) {
                    op->connecting_fd = fd;
                    int32_t action = opal_io_wait(&op->wait, fd, POLLOUT);
                    if (action == OPAL_ASYNC_IO_WAIT) return action;
                    error = op->wait.error;
                }
            }
        }
    } else if (op->wait.events & POLLOUT) {
        /* poll failure wakes the registration with POLLERR alone. SO_ERROR
         * may still be zero on a pending socket; require actual writability. */
        int status = 0;
        socklen_t size = sizeof(status);
        if (!getsockopt(fd, SOL_SOCKET, SO_ERROR, &status, &size) && !status) error = NULL;
    }
    op->connecting_fd = -1;
    if (!error) error = opal_tcp_adopt(op, fd, NULL);
    if (error && fd >= 0) close(fd);
    op->result.error = error;
    opal_async_publish(data, &op->result);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *opal_tcp_acquire(const char *address, OpalAsyncResume resume) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalTcpOperation), resume);
    OpalTcpOperation *op = opal_async_frame(task);
    op->connecting_fd = -1;
    size_t length = strnlen(address, sizeof(op->address));
    if (length < sizeof(op->address)) memcpy(op->address, address, length + 1);
    return task;
}

OpalAsyncTask *opal_async_listen_tcp(const char *address) {
    return opal_tcp_acquire(address, opal_tcp_listen_step);
}

/* The HTTP listener uses the same descriptor and admission discipline;
 * only its checked request source may consume accepted sockets. */
OpalAsyncTask *opal_async_listen_http(const char *address) {
    return opal_async_listen_tcp(address);
}

OpalAsyncTask *opal_async_connect_tcp(const char *address) {
    return opal_tcp_acquire(address, opal_tcp_connect_step);
}

static void opal_tcp_release_operation(void *data) {
    OpalTcpOperation *op = data;
    if (op->handle->active == opal_async_owner(data)) op->handle->active = NULL;
    if (op->bytes) opal_rc_dec(op->bytes);
    op->bytes = NULL;
    opal_rc_dec(op->handle);
    op->handle = NULL;
}

static int32_t opal_tcp_finish(OpalTcpOperation *op, const char *error) {
    /* No replay after partial progress, even on registration failure. */
    if (error && (op->written || op->prefix_used)) opal_tcp_retire_partial(op->handle);
    opal_tcp_release_operation(op);
    op->result.error = error;
    opal_async_publish(op, &op->result);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_tcp_park(OpalTcpOperation *op, short events) {
    int32_t action = opal_io_wait(&op->wait, op->handle->fd, events);
    return action == OPAL_ASYNC_IO_WAIT ? action : opal_tcp_finish(op, op->wait.error);
}

enum { OPAL_TCP_CHUNK = 65536 };

static ssize_t opal_tcp_receive(OpalTcpHandle *handle, void *target, size_t count) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (handle->script) {
        OpalScriptPeer *peer = handle->script;
        if (peer->window) {
            size_t n = peer->length - peer->offset;
            if (n > count) n = count;
            if (n > peer->window) n = peer->window;
            if (n) memcpy(target, peer->frame + peer->offset, n);
            peer->offset += n;
            return (ssize_t)n;
        }
        if (peer->sent != peer->expected) {
            opal_script_failure = "scripted TCP read before complete request";
            errno = EIO;
            return -1;
        }
        return 0; /* Disconnect before acknowledgement. */
    }
#endif
    return recv(handle->fd, target, count, 0);
}

static int32_t opal_tcp_read(OpalTcpOperation *op) {
    if (!op->bytes) op->bytes = opal_bytes_try_storage((size_t)op->maximum, 1);
    if (!op->bytes) return opal_tcp_finish(op, "AllocationFailureError");
    ssize_t n = opal_tcp_receive(op->handle, op->bytes->data, (size_t)op->maximum);
    if (n < 0) {
        if ((errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) && !(op->wait.events & POLLERR))
            return opal_tcp_park(op, POLLIN);
        return opal_tcp_finish(op, "TcpReadError");
    }
    /* The private tail never becomes part of the observable slice. EOF is
     * an initialized empty buffer, not a missing success packet. */
    op->bytes->length = (size_t)n;
    op->result.value = op->bytes;
    op->bytes = NULL;
    return opal_tcp_finish(op, NULL);
}

/* Never request bytes from the next frame. The only empty success is a
 * clean EOF before any prefix byte. Decode as unsigned before allocation. */
static int32_t opal_tcp_read_frame(OpalTcpOperation *op) {
    int header = op->prefix_used < sizeof(op->prefix);
    void *target = header ? (unsigned char *)&op->prefix + op->prefix_used :
                            op->bytes->data + op->written;
    size_t remaining = header ? sizeof(op->prefix) - op->prefix_used :
                                op->bytes->length - op->written;
    ssize_t n = opal_tcp_receive(op->handle, target, remaining);
    if (n < 0) {
        if ((errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) && !(op->wait.events & POLLERR))
            return opal_tcp_park(op, POLLIN);
        return opal_tcp_finish(op, "TcpReadError");
    }
    if (!n) {
        if (op->prefix_used) return opal_tcp_finish(op, "TcpTruncatedFrameError");
        op->result.value = opal_bytes_try_storage(0, 1);
        return opal_tcp_finish(op, op->result.value ? NULL : "AllocationFailureError");
    }
    if (header) {
        op->prefix_used += (size_t)n;
        if (op->prefix_used == sizeof(op->prefix)) {
            uint32_t size = ntohl(op->prefix);
            if (!size || size > (uint32_t)op->maximum)
                return opal_tcp_finish(op, "InvalidTcpFrameSizeError");
            op->bytes = opal_bytes_try_storage(size, 1);
            if (!op->bytes) return opal_tcp_finish(op, "AllocationFailureError");
        }
        return OPAL_ASYNC_YIELD;
    }
    op->written += (size_t)n;
    if (op->written != op->bytes->length) return OPAL_ASYNC_YIELD;
    op->result.value = op->bytes;
    op->bytes = NULL;
    return opal_tcp_finish(op, NULL);
}

static ssize_t opal_tcp_send(OpalTcpHandle *handle, const void *data, size_t size, int flags) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (handle->script) return opal_script_send(handle->script, data, size);
#endif
    return send(handle->fd, data, size, flags);
}

static int opal_tcp_live(OpalTcpHandle *handle) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (handle->script) return 1;
#endif
    return handle->fd >= 0;
}

static int32_t opal_tcp_write(OpalTcpOperation *op) {
    int header = op->framed && op->prefix_used < sizeof(op->prefix);
    if (header && (op->maximum < 1 || op->maximum > OPAL_TCP_CHUNK ||
                   !op->bytes->length || op->bytes->length > (size_t)op->maximum))
        return opal_tcp_finish(op, "InvalidTcpFrameSizeError");
    size_t remaining = header ? sizeof(op->prefix) - op->prefix_used : op->bytes->length - op->written;
    if (!remaining) return opal_tcp_finish(op, NULL);
    size_t amount = remaining < OPAL_TCP_CHUNK ? remaining : OPAL_TCP_CHUNK;
    int flags = 0;
#ifdef MSG_NOSIGNAL
    flags = MSG_NOSIGNAL;
#endif
    const void *source = header ? (unsigned char *)&op->prefix + op->prefix_used : op->bytes->data + op->written;
    ssize_t n = opal_tcp_send(op->handle, source, amount, flags);
    if (n <= 0) {
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) && !(op->wait.events & POLLERR))
            return opal_tcp_park(op, POLLOUT);
        return opal_tcp_finish(op, "TcpWriteError");
    }
    if (header) {
        op->prefix_used += (size_t)n;
        return OPAL_ASYNC_YIELD;
    }
    op->written += (size_t)n;
    /* At most one syscall per turn, including continuously writable peers. */
    return op->written == op->bytes->length ? opal_tcp_finish(op, NULL) : OPAL_ASYNC_YIELD;
}

static void opal_tcp_link_peer(OpalTcpHandle *listener, OpalTcpHandle *peer) {
    opal_rc_inc(listener);
    peer->listener = listener;
    peer->next = listener->peers;
    if (peer->next) peer->next->previous = peer;
    listener->peers = peer;
    ++listener->clients;
}

#ifdef OPAL_VIRTUAL_TEST_REPLAY
/* Use a real scheduler registration, not a busy yield that prevents the
 * virtual clock from advancing. The parent must join it even on stop. */
static int opal_script_park(OpalTcpOperation *op, OpalTcpHandle *handle) {
    OpalScriptPeer *peer = handle->script;
    if (!peer || !peer->stall || peer->length != peer->offset) return 0;
    op->stall = opal_async_sleep_ms(INT32_MAX);
    opal_async_wait(op, op->stall);
    return 1;
}

static void opal_script_join(OpalTcpOperation *op, OpalTcpHandle *handle) {
    if (op->stall) {
        /* An interrupted timer has no packet. A natural expiry means EOF. */
        if (op->stall->result) {
            opal_async_take(op->stall);
            if (handle->script) handle->script->stall = 0;
        }
        opal_async_release(op->stall);
        op->stall = NULL;
    }
}
#endif

/* Exclusivity starts with activation, never at cold construction. The
 * non-owning active link is cleared before dropping the operation's share. */
static int32_t opal_tcp_step(void *data) {
    OpalTcpOperation *op = data;
    OpalTcpHandle *handle = op->handle;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    opal_script_join(op, handle);
#endif
    if (opal_current_task->deadline_owner && !opal_current_task->stop_requested)
        opal_deadline_poll(opal_current_task);
    if (opal_current_task->stop_requested) {
        if (op->written || op->prefix_used) opal_tcp_retire_partial(handle);
        opal_tcp_release_operation(op);
        return OPAL_ASYNC_CANCELLED;
    }
    /* A decided poll error survives a later intentional seal. Disarming
     * an undecided wait instead clears events and delivers normal EOF. */
    if (op->kind == OPAL_TCP_ACCEPT && (op->wait.events & (POLLERR | POLLNVAL)))
        return opal_tcp_finish(op, "TcpAcceptError");
    int scripted = 0;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    scripted = handle->script != NULL;
#endif
    if (!opal_tcp_live(handle)) {
        const char *failure = op->kind == OPAL_TCP_ACCEPT ? NULL :
            (op->kind == OPAL_TCP_READ ? "TcpReadError" : "TcpWriteError");
        return opal_tcp_finish(op, failure);
    }
    if (handle->active && handle->active != opal_current_task) return opal_tcp_finish(op, "TcpBusyError");
    handle->active = opal_current_task;
    if (opal_running_queue->virtual_time && !scripted) return opal_tcp_finish(op, "TcpUnavailableError");
    if (op->kind == OPAL_TCP_READ) {
        if (handle->listener && handle->listener->stopped) {
            /* A prefix or partially filled request was never admitted. The
             * operation drops its private buffer, publishing only EOF. */
            if (op->wait.events & (POLLERR | POLLNVAL)) return opal_tcp_finish(op, "TcpReadError");
            op->result.value = opal_bytes_try_storage(0, 1);
            return opal_tcp_finish(op, op->result.value ? NULL : "AllocationFailureError");
        }
        if (op->maximum < 1 || op->maximum > OPAL_TCP_CHUNK)
            return opal_tcp_finish(op, op->framed ? "InvalidTcpFrameSizeError" : "InvalidTcpReadSizeError");
#ifdef OPAL_VIRTUAL_TEST_REPLAY
        if (opal_script_park(op, handle)) return OPAL_ASYNC_WAIT;
#endif
        return op->framed ? opal_tcp_read_frame(op) : opal_tcp_read(op);
    }
    if (op->kind == OPAL_TCP_WRITE) return opal_tcp_write(op);
    if (handle->clients >= OPAL_IO_LIMIT) return opal_tcp_finish(op, "TcpCapacityError");
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (scripted) {
        OpalScriptPeer *script = handle->script;
        if (script->attempts) return opal_tcp_finish(op, NULL); /* finite source */
        ++script->attempts;
        const char *failure = opal_tcp_adopt(op, -1, NULL);
        if (!failure) {
            OpalTcpHandle *peer = op->result.value;
            peer->script = script;
            ++script->active;
            opal_tcp_link_peer(handle, peer);
        }
        return opal_tcp_finish(op, failure);
    }
#endif
#if defined(__linux__)
    int fd = accept4(handle->fd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC);
#else
    int fd = accept(handle->fd, NULL, NULL);
#endif
    if (fd < 0) {
        if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR || errno == ECONNABORTED)
            return opal_tcp_park(op, POLLIN);
        return opal_tcp_finish(op, "TcpAcceptError");
    }
    const char *error = opal_tcp_configure(fd) ? opal_tcp_adopt(op, fd, NULL) : "TcpAcceptError";
    if (error) close(fd);
    else opal_tcp_link_peer(handle, op->result.value);
    return opal_tcp_finish(op, error);
}

static OpalAsyncTask *opal_tcp_operation(OpalTcpHandle *handle, OpalTcpKind kind) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalTcpOperation), opal_tcp_step);
    OpalTcpOperation *op = opal_async_frame(task);
    opal_rc_inc(handle);
    op->handle = handle;
    op->kind = kind;
    opal_async_set_cold_drop(task, opal_tcp_release_operation);
    return task;
}

OpalAsyncTask *opal_std_tcp_accept(OpalTcpHandle *listener) {
    if (!listener->address) abort();
    return opal_tcp_operation(listener, OPAL_TCP_ACCEPT);
}

static OpalAsyncTask *opal_tcp_next_peer(void *source) {
    return opal_std_tcp_accept(source);
}
static const char *opal_tcp_seal_source(void *source) { return opal_std_tcp_close(source); }
static const char *opal_tcp_retire_item(void *item) { return __opal_using_cleanup_tcp_close(item); }
static void opal_tcp_release_source(void *source) { opal_rc_dec(source); }

OpalAsyncTask *opal_std_tcp_each(OpalTcpHandle *listener, int32_t limit,
        void *callback, OpalEachFactory make, void (*drop)(void *),
        void (*dispose)(void *), int32_t checked) {
    static const OpalScopedSource source = {
        opal_tcp_next_peer, opal_tcp_seal_source, opal_tcp_retire_item, opal_tcp_release_source
    };
    if (!listener->address || !checked) abort();
    OpalAsyncTask *owner = opal_each_new(limit, callback, make, drop, dispose, checked);
    OpalEach *each = opal_async_frame(owner);
    opal_rc_inc(listener);
    each->source = listener;
    each->scoped = &source;
    return owner;
}

/* Transfer directly from the completed pull into the iteration slot.
 * No checkpoint is legal until its implicit close has been registered. */
int32_t opal_std_tcp_take_peer(OpalAsyncTask *pull, void *destination, size_t size, const char **failure) {
    if (size != sizeof(OpalTcpHandle *) || pull->resume != opal_tcp_step) abort();
    OpalAsyncVoidResult *result = opal_std_async_take_checked(pull, offsetof(OpalAsyncVoidResult, error));
    *failure = result->error;
    int32_t present = !result->error && result->value;
    if (present) memcpy(destination, &result->value, size);
    opal_async_release(pull);
    return present;
}

OpalAsyncTask *opal_std_tcp_read_bytes(OpalTcpHandle *peer, int32_t maximum) {
    if (peer->address) abort();
    OpalAsyncTask *task = opal_tcp_operation(peer, OPAL_TCP_READ);
    OpalTcpOperation *op = opal_async_frame(task);
    op->maximum = maximum;
    return task;
}

OpalAsyncTask *opal_std_tcp_write_all(OpalTcpHandle *peer, OpalBytes *bytes) {
    if (peer->address) abort();
    OpalAsyncTask *task = opal_tcp_operation(peer, OPAL_TCP_WRITE);
    OpalTcpOperation *op = opal_async_frame(task);
    opal_rc_inc(bytes);
    op->bytes = bytes;
    return task;
}

OpalAsyncTask *opal_std_tcp_read_frame(OpalTcpHandle *peer, int32_t maximum) {
    OpalAsyncTask *task = opal_std_tcp_read_bytes(peer, maximum);
    OpalTcpOperation *op = opal_async_frame(task);
    op->framed = 1;
    return task;
}

OpalAsyncTask *opal_std_tcp_write_frame(OpalTcpHandle *peer, OpalBytes *bytes, int32_t maximum) {
    OpalAsyncTask *task = opal_std_tcp_write_all(peer, bytes);
    OpalTcpOperation *op = opal_async_frame(task);
    op->framed = 1;
    op->maximum = maximum;
    if (bytes->length <= OPAL_TCP_CHUNK) op->prefix = htonl((uint32_t)bytes->length);
    return task;
}
#endif
#endif
