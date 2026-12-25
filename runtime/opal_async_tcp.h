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
typedef struct {
    int fd;
    char *address;
    OpalAsyncTask *active;
} OpalTcpHandle;

typedef struct {
    OpalIoWait wait;
    OpalAsyncVoidResult result;
    OpalTcpHandle *handle;
    char address[OPAL_TCP_ADDRESS];
} OpalTcpOperation;

/* Invalidate before close (including EINTR). Never retry a possibly reused
 * descriptor. A stopped listener wakes a parked pull with normal EOF. */
const char *opal_std_tcp_close(OpalTcpHandle *handle) {
    int fd = handle->fd;
    if (fd < 0) return NULL;
    handle->fd = -1;
    OpalAsyncTask *task = handle->active;
    if (task && task->wait_queue) {
        OpalAsyncQueue *q = task->wait_queue;
        if (q != opal_running_queue) abort();
        opal_io_cancel(q, task);
    }
    return close(fd) == 0 ? NULL : "TcpCloseError";
}

static void opal_tcp_drop(void *data, void ***stack, size_t *count, size_t *capacity) {
    OpalTcpHandle *handle = data;
    if (handle->active) abort();
    (void)opal_std_tcp_close(handle);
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
    *handle = (OpalTcpHandle){fd, text, NULL};
    op->result.value = handle;
    return NULL;
}

static const char *opal_tcp_bind(OpalTcpOperation *op) {
    char *port = strchr(op->address, ':');
    if (!port || !port[1]) return "InvalidTcpAddressError";
    *port++ = '\0';
    unsigned number = 0;
    for (; *port; ++port) {
        if (*port < '0' || *port > '9') return "InvalidTcpAddressError";
        number = number * 10 + (unsigned)(*port - '0');
        if (number > UINT16_MAX) return "InvalidTcpAddressError";
    }
    struct sockaddr_in local = {.sin_family = AF_INET, .sin_port = htons((uint16_t)number)};
    if (inet_pton(AF_INET, op->address, &local.sin_addr) != 1) return "InvalidTcpAddressError";
    if (opal_running_queue->virtual_time) return "TcpUnavailableError";
#ifdef SOCK_CLOEXEC
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
#else
    int fd = socket(AF_INET, SOCK_STREAM, 0);
#endif
    if (fd < 0) return "TcpBindError";
    const char *error = "TcpBindError";
    socklen_t length = sizeof(local);
    if (opal_tcp_configure(fd) && !bind(fd, (struct sockaddr *)&local, length) &&
        !listen(fd, OPAL_TCP_BACKLOG) && !getsockname(fd, (struct sockaddr *)&local, &length)) {
        char address[OPAL_TCP_ADDRESS];
        int size = snprintf(address, sizeof(address), "%s:%u", op->address, (unsigned)ntohs(local.sin_port));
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

OpalAsyncTask *opal_async_listen_tcp(const char *address) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalTcpOperation), opal_tcp_listen_step);
    OpalTcpOperation *op = opal_async_frame(task);
    size_t length = strnlen(address, sizeof(op->address));
    if (length < sizeof(op->address)) memcpy(op->address, address, length + 1);
    return task;
}

static void opal_tcp_release_operation(void *data) {
    OpalTcpOperation *op = data;
    if (op->handle->active == opal_async_owner(data)) op->handle->active = NULL;
    opal_rc_dec(op->handle);
    op->handle = NULL;
}

static int32_t opal_tcp_finish(OpalTcpOperation *op, const char *error) {
    opal_tcp_release_operation(op);
    op->result.error = error;
    opal_async_publish(op, &op->result);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_tcp_park(OpalTcpOperation *op, short events) {
    int32_t action = opal_io_wait(&op->wait, op->handle->fd, events);
    return action == OPAL_ASYNC_IO_WAIT ? action : opal_tcp_finish(op, op->wait.error);
}

static int32_t opal_tcp_accept_step(void *data) {
    OpalTcpOperation *op = data;
    OpalTcpHandle *handle = op->handle;
    if (opal_current_task->deadline_owner && !opal_current_task->stop_requested)
        opal_deadline_poll(opal_current_task);
    if (opal_current_task->stop_requested) {
        opal_tcp_release_operation(op);
        return OPAL_ASYNC_CANCELLED;
    }
    if (handle->fd < 0) return opal_tcp_finish(op, NULL);
    if (handle->active && handle->active != opal_current_task) return opal_tcp_finish(op, "TcpBusyError");
    handle->active = opal_current_task;
    if (opal_running_queue->virtual_time) return opal_tcp_finish(op, "TcpUnavailableError");
    if (op->wait.events & (POLLERR | POLLNVAL)) return opal_tcp_finish(op, "TcpAcceptError");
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
    return opal_tcp_finish(op, error);
}

OpalAsyncTask *opal_std_tcp_accept(OpalTcpHandle *listener) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalTcpOperation), opal_tcp_accept_step);
    OpalTcpOperation *op = opal_async_frame(task);
    opal_rc_inc(listener);
    op->handle = listener;
    opal_async_set_cold_drop(task, opal_tcp_release_operation);
    return task;
}
#endif
#endif
