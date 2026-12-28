/* One scheduler-local session per accepted HTTP socket. The dispatcher
 * owns the peer's close right. Operations retain the session, not that
 * right, and publish only complete head fields and verified body bytes. */
#ifndef OPAL_HTTP_EXCHANGE_H
#define OPAL_HTTP_EXCHANGE_H
#if !OPAL_WINDOWS

typedef struct {
    char *method, *uri;
    OpalBytes *headers;
    OpalTcpHandle *peer;
    int status, claimed, consumed, retire, committed, finished;
    int writer_open;
    size_t response_bytes;
    OpalRequestHead head;
    OpalRequestBody decoder; /* Cumulative framing and payload limits across pulls. */
    size_t offset, length;
    char input[8192];
} OpalServerExchange;

enum { OPAL_SERVER_IDLE_MS = 5000 };

typedef struct {
    OpalAsyncTask *child;
    int64_t deadline;
} OpalServerIdle;

typedef struct {
    short events;
    const char *error;
} OpalServerReadyResult;

typedef struct {
    OpalIoWait wait;
    OpalServerReadyResult result;
    int fd;
    short events;
    int parked;
} OpalServerReady;

static void opal_server_ready_dispose(void *data) {
    OpalServerReadyResult *result = data;
    opal_string_release((char *)result->error);
}

static int32_t opal_server_ready_step(void *data) {
    OpalServerReady *ready = data;
    if (opal_async_cancel_requested()) return OPAL_ASYNC_CANCELLED;
    if (!ready->parked) {
        ready->parked = 1;
        int32_t action = opal_io_wait(&ready->wait, ready->fd, ready->events);
        if (action == OPAL_ASYNC_IO_WAIT) return action;
    }
    ready->result = (OpalServerReadyResult){ready->wait.events, ready->wait.error};
    opal_async_publish(data, &ready->result);
    return OPAL_ASYNC_DONE;
}

static const char *opal_server_idle_error(short events, const char *cause) {
    return opal_error_attach_cause(events == POLLIN ? "TcpReadError" : "TcpWriteError", cause);
}

/* A readiness event permits a retry; only a successful transfer renews the
 * idle budget. The structured wait drains both registrations before the
 * operation can retire the descriptor or publish a checked result. */
static const char *opal_server_idle_wait(void *frame, OpalServerIdle *idle, int fd, short events) {
    int64_t now = opal_queue_now(opal_running_queue);
    if (!idle->deadline)
        idle->deadline = now > INT64_MAX - OPAL_SERVER_IDLE_MS ? INT64_MAX : now + OPAL_SERVER_IDLE_MS;
    if (now >= idle->deadline) return opal_server_idle_error(events, "TimeoutError");
    OpalAsyncTask *task = opal_async_new(sizeof(OpalServerReady), opal_server_ready_step);
    OpalServerReady *ready = opal_async_frame(task);
    ready->fd = fd;
    ready->events = events;
    idle->child = opal_async_timeout(task, (int32_t)(idle->deadline - now), sizeof(ready->result.events),
                                    offsetof(OpalServerReadyResult, error), 1, opal_server_ready_dispose);
    idle->child->dispose_result = opal_server_ready_dispose;
    opal_async_wait(frame, idle->child);
    return NULL;
}

static const char *opal_server_idle_take(OpalServerIdle *idle, OpalIoWait *wait, short events) {
    if (!idle->child) return NULL;
    OpalServerReadyResult *result = opal_async_take(idle->child);
    const char *error = result->error;
    wait->events = result->events;
    opal_async_release(idle->child);
    idle->child = NULL;
    if (error && !strcmp(error, "TimeoutError")) {
        const char *failure = opal_server_idle_error(events, error);
        opal_string_release((char *)error);
        return failure;
    }
    if (!error && opal_queue_now(opal_running_queue) >= idle->deadline)
        return opal_server_idle_error(events, "TimeoutError");
    return error;
}

typedef struct {
    OpalTcpOperation io; /* Mandatory readiness and stop_accepting prefix. */
    OpalServerExchange *exchange;
    OpalServerIdle idle;
    size_t interim;
    int reading_body, started, streaming, first;
} OpalServerRead;

static void opal_server_exchange_drop(void *data, void ***stack, size_t *top, size_t *cap) {
    OpalServerExchange *exchange = data;
    opal_string_drop_child(exchange->method, stack, top, cap);
    opal_string_drop_child(exchange->uri, stack, top, cap);
    opal_rc_drop_child(exchange->headers, stack, top, cap);
    opal_rc_drop_child(exchange->peer, stack, top, cap);
}

static OpalServerExchange *opal_server_exchange(OpalTcpHandle *peer) {
    OpalServerExchange *exchange = opal_rc_alloc(sizeof(*exchange), opal_server_exchange_drop);
    if (exchange) {
        opal_rc_inc(peer);
        exchange->peer = peer;
    }
    return exchange;
}

/* Only after the previous callback and its entire subtree have joined.
 * Keep the unread suffix, including an already pipelined next request. */
static void opal_server_reset(OpalServerExchange *exchange) {
    if (exchange->peer->active || !exchange->consumed || exchange->retire) abort();
    opal_string_release(exchange->method);
    opal_string_release(exchange->uri);
    opal_rc_dec(exchange->headers);
    exchange->method = exchange->uri = NULL;
    exchange->headers = NULL;
    exchange->status = exchange->claimed = exchange->consumed = 0;
    if (exchange->writer_open) abort();
    exchange->response_bytes = 0;
    exchange->committed = exchange->finished = 0;
    memset(&exchange->head, 0, offsetof(OpalRequestHead, data));
}

static char *opal_server_text(const char *source, size_t size) {
    char *text = opal_string_alloc(size + 1);
    if (text) {
        memcpy(text, source, size);
        text[size] = 0;
    }
    return text;
}

static const char *opal_server_fields(OpalServerExchange *exchange) {
    const OpalRequestHead *head = &exchange->head;
    size_t n = head->length - head->fields_start - 2;
    exchange->method = opal_server_text(head->data, head->method);
    exchange->uri = opal_server_text(head->data + head->method + 1, head->target);
    exchange->headers = opal_bytes_try_storage(n, 1);
    if (!exchange->method || !exchange->uri || !exchange->headers) return "AllocationFailureError";
    memcpy(exchange->headers->data, head->data + head->fields_start, n);
    exchange->consumed = !head->transfer && !head->content;
    return NULL;
}

static void opal_server_read_drop(void *data) {
    OpalServerRead *read = data;
    OpalTcpHandle *peer = read->exchange->peer;
    if (read->idle.child) opal_async_dispose(read->idle.child);
    if (peer->active == opal_async_owner(data)) peer->active = NULL;
    if (read->io.bytes) opal_rc_dec(read->io.bytes);
    opal_rc_dec(read->exchange);
}

static int32_t opal_server_read_finish(OpalServerRead *read, const char *error) {
    if (error && read->started) {
        read->exchange->retire = 1;
        if (read->interim && read->exchange->head.expect_continue)
            opal_tcp_retire_partial(read->exchange->peer);
    }
    read->io.result.error = error;
    opal_server_read_drop(read);
    opal_async_publish(read, &read->io.result);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_server_read_wait(OpalServerRead *read, short events) {
    if (errno == EINTR) return OPAL_ASYNC_YIELD;
    if ((errno == EAGAIN || errno == EWOULDBLOCK) && !(read->io.wait.events & POLLERR)) {
        int fd = read->exchange->peer->fd;
        if (read->reading_body) {
            const char *error = opal_server_idle_wait(read, &read->idle, fd, events);
            return error ? opal_server_read_finish(read, error) : OPAL_ASYNC_WAIT;
        }
        int32_t action = opal_io_wait(&read->io.wait, fd, events);
        if (action == OPAL_ASYNC_IO_WAIT) return action;
        return opal_server_read_finish(read, read->io.wait.error);
    }
    return opal_server_read_finish(read, events == POLLIN ? "TcpReadError" : "TcpWriteError");
}

static const char *opal_server_begin_body(OpalServerRead *read) {
    OpalServerExchange *exchange = read->exchange;
    const OpalRequestHead *head = &exchange->head;
    if (read->io.maximum < 0 || read->io.maximum > OPAL_REQUEST_BODY_LIMIT) return "HttpRequestSizeError";
    size_t limit = (size_t)read->io.maximum;
    if (head->content > limit) return "HttpRequestSizeError";
    if (!read->streaming || read->first)
        exchange->decoder = (OpalRequestBody){.limit = limit, .chunked = head->transfer, .remaining = head->content};
    if (read->streaming && exchange->consumed) return NULL;
    size_t capacity = head->transfer ? limit : exchange->decoder.remaining;
    if (read->streaming && capacity > sizeof(exchange->input)) capacity = sizeof(exchange->input);
    read->io.bytes = opal_bytes_try_storage(capacity, 1);
    return read->io.bytes ? NULL : "AllocationFailureError";
}

/* Handle Expect only after the caller's limit is known. A partial
 * informational response is not a final response and cannot be replayed. */
static int32_t opal_server_continue(OpalServerRead *read) {
    static const char header[] = "HTTP/1.1 100 Continue\r\n\r\n";
    int flags = 0;
#ifdef MSG_NOSIGNAL
    flags = MSG_NOSIGNAL;
#endif
    ssize_t sent = opal_tcp_send(read->exchange->peer, header + read->interim,
                        sizeof(header) - 1 - read->interim, flags);
    if (sent < 0) return opal_server_read_wait(read, POLLOUT);
    if (!sent) return opal_server_read_finish(read, "TcpWriteError");
    read->idle.deadline = 0;
    read->interim += (size_t)sent;
    if (read->interim == sizeof(header) - 1) read->exchange->head.expect_continue = 0;
    return OPAL_ASYNC_YIELD;
}

static int32_t opal_server_read_step(void *data) {
    OpalServerRead *read = data;
    OpalServerExchange *exchange = read->exchange;
    OpalTcpHandle *peer = exchange->peer;
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    opal_script_join(&read->io, peer);
#endif
    if (opal_async_cancel_requested()) {
        if (read->started) exchange->retire = 1;
        if (read->interim && exchange->head.expect_continue) opal_tcp_retire_partial(peer);
        opal_server_read_drop(read);
        return OPAL_ASYNC_CANCELLED;
    }
    if (!read->started) {
        if (peer->active) return opal_server_read_finish(read, "TcpBusyError");
        int continuing = read->streaming && !read->first;
        if (read->reading_body && (exchange->claimed != continuing || exchange->committed || exchange->retire))
            return opal_server_read_finish(read, "HttpBodyConsumedError");
        read->started = 1;
        peer->active = opal_current_task;
        if (read->reading_body) {
            exchange->claimed = 1;
            const char *error = opal_server_begin_body(read);
            if (error || (read->streaming && exchange->consumed))
                return opal_server_read_finish(read, error); /* NULL value is EOF, not empty Bytes. */
        }
    }
    int sending = read->reading_body && exchange->head.expect_continue && !exchange->consumed;
    const char *error = opal_server_idle_take(&read->idle, &read->io.wait, sending ? POLLOUT : POLLIN);
    if (error) return opal_server_read_finish(read, error);
    if (!opal_tcp_live(peer) || (read->io.wait.events & (POLLERR | POLLNVAL)))
        return opal_server_read_finish(read, sending ? "TcpWriteError" : "TcpReadError");
    if (!read->reading_body && peer->listener && peer->listener->stopped) {
        exchange->retire = 1;
        return opal_server_read_finish(read, NULL);
    }
    if (sending) return opal_server_continue(read);
    if (exchange->offset == exchange->length && !(read->reading_body && exchange->consumed)) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
        if (opal_script_park(&read->io, peer)) return OPAL_ASYNC_WAIT;
#endif
        ssize_t n = opal_tcp_receive(peer, exchange->input, sizeof(exchange->input));
        if (n < 0) return opal_server_read_wait(read, POLLIN);
        if (!n) {
            exchange->retire = 1;
            if (!read->reading_body && exchange->head.length) exchange->status = 400;
            return opal_server_read_finish(read, read->reading_body ? "HttpIncompleteBodyError" : NULL);
        }
        read->idle.deadline = 0;
        exchange->offset = 0;
        exchange->length = (size_t)n;
    }
    const char *input = exchange->input + exchange->offset;
    size_t available = exchange->length - exchange->offset, used;
    if (!read->reading_body) {
        exchange->status = opal_head_feed(&exchange->head, input, available, &used);
        exchange->offset += used;
        if (!exchange->status) return OPAL_ASYNC_YIELD;
        if (exchange->status != 1) exchange->retire = 1;
        return opal_server_read_finish(read, exchange->status == 1 ? opal_server_fields(exchange) : NULL);
    }
    OpalBytes *bytes = read->io.bytes;
    size_t offset = read->streaming ? 0 : exchange->decoder.total, made;
    int status = opal_body_feed(&exchange->decoder, input, available, &used,
                                offset ? bytes->data + offset : bytes->data, bytes->length - offset, &made);
    exchange->offset += used;
    if (status > 1) return opal_server_read_finish(read, status == 413 ? "HttpRequestSizeError" : "HttpIncompleteBodyError");
    if (!status && !(read->streaming && made)) return OPAL_ASYNC_YIELD;
    exchange->consumed = status == 1;
    if (read->streaming && !made) return opal_server_read_finish(read, NULL);
    bytes->length = offset + made;
    read->io.result.value = bytes;
    read->io.bytes = NULL;
    return opal_server_read_finish(read, NULL);
}

static OpalAsyncTask *opal_server_next(OpalServerExchange *exchange) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalServerRead), opal_server_read_step);
    OpalServerRead *read = opal_async_frame(task);
    read->io.kind = OPAL_TCP_READ;
    opal_rc_inc(exchange);
    read->exchange = exchange;
    opal_async_set_cold_drop(task, opal_server_read_drop);
    return task;
}

OpalAsyncTask *opal_std_http_read_all(OpalServerExchange *exchange, int32_t maximum) {
    OpalAsyncTask *task = opal_server_next(exchange);
    OpalServerRead *read = opal_async_frame(task);
    read->io.kind = OPAL_HTTP_BODY_READ;
    read->reading_body = 1;
    read->io.maximum = maximum;
    return task;
}

/* Each operation borrows the session only through its own retained share.
 * No background read survives a break. An unfinished body keeps consumed
 * false, forcing retirement before another request could use this socket. */
OpalAsyncTask *opal_std_http_pull(OpalServerExchange *exchange, int32_t first) {
    OpalAsyncTask *task = opal_std_http_read_all(exchange, OPAL_REQUEST_BODY_LIMIT);
    OpalServerRead *read = opal_async_frame(task);
    read->streaming = 1;
    read->first = first;
    return task;
}

int32_t opal_std_http_take_chunk(OpalAsyncTask *task, void *out, size_t size, const char **failure) {
    if (size != sizeof(OpalBytes *) || task->resume != opal_server_read_step) abort();
    OpalAsyncVoidResult *packet = opal_std_async_take_checked(task, offsetof(OpalAsyncVoidResult, error));
    *failure = packet->error;
    int32_t present = !packet->error && packet->value;
    if (present) memcpy(out, &packet->value, size);
    opal_async_release(task);
    return present;
}
#endif
#endif
