/* Outbound HTTP/1.1. The first accepted header byte commits the status;
 * after that point an interrupted message must close the connection. */
#ifndef OPAL_HTTP_RESPOND_H
#define OPAL_HTTP_RESPOND_H
#if !OPAL_WINDOWS

typedef struct {
    OpalTcpOperation io;
    OpalServerExchange *exchange;
    int32_t status;
    size_t header_length, body_length;
    int close;
    char media[256], allow[48], header[512];
} OpalServerWrite;

static const char *opal_server_reason(int32_t status) {
    switch (status) {
        case 200: return "OK";
        case 201: return "Created";
        case 204: return "No Content";
        case 400: return "Bad Request";
        case 404: return "Not Found";
        case 405: return "Method Not Allowed";
        case 408: return "Request Timeout";
        case 413: return "Content Too Large";
        case 414: return "URI Too Long";
        case 417: return "Expectation Failed";
        case 431: return "Request Header Fields Too Large";
        case 500: return "Internal Server Error";
        case 503: return "Service Unavailable";
        case 504: return "Gateway Timeout";
        default: return "";
    }
}

static const char *opal_server_write_begin(OpalServerWrite *write) {
    OpalServerExchange *exchange = write->exchange;
    OpalTcpHandle *peer = exchange->peer;
    if (exchange->committed) return "HttpResponseCommittedError";
    if (peer->active) return "TcpBusyError";
    int32_t code = write->status;
    size_t length = write->io.bytes->length;
    if (length > OPAL_REQUEST_BODY_LIMIT) return "HttpResponseSizeError";
    int no_length = code == 204 || code == 304;
    if (!write->media[0] || code < 200 || code > 599 ||
        ((no_length || code == 205) && length)) return "InvalidHttpResponseError";
    if (exchange->method && !strcmp(exchange->method, "CONNECT") && code < 300)
        return "InvalidHttpResponseError"; /* No tunnel handoff. */
    if (write->close || !exchange->consumed || exchange->head.close || (peer->listener && peer->listener->stopped))
        exchange->retire = 1;
    char size[64] = {0};
    if (!no_length) snprintf(size, sizeof(size), "Content-Length: %zu\r\n", length);
    int n = snprintf(write->header, sizeof(write->header),
        "HTTP/1.1 %d %s\r\nContent-Type: %s\r\n%s%s%s\r\n", (int)code,
        opal_server_reason(code), write->media, size, write->allow, exchange->retire ? "Connection: close\r\n" : "");
    if (n <= 0 || (size_t)n >= sizeof(write->header)) return "InvalidHttpResponseError";
    write->header_length = (size_t)n;
    write->body_length = exchange->method && !strcmp(exchange->method, "HEAD") ? 0 : length;
    peer->active = opal_current_task;
    return NULL;
}

static void opal_server_write_drop(void *data) {
    OpalServerWrite *write = data;
    OpalServerExchange *exchange = write->exchange;
    OpalTcpHandle *peer = exchange->peer;
    if (peer->active == opal_async_owner(data)) {
        peer->active = NULL;
        if (!exchange->finished) {
            exchange->retire = 1;
            if (exchange->committed) opal_tcp_retire_partial(peer);
        }
    }
    opal_rc_dec(write->io.bytes);
    opal_rc_dec(exchange);
}

static int32_t opal_server_write_finish(OpalServerWrite *write, const char *error) {
    write->io.result.error = error;
    opal_server_write_drop(write);
    opal_async_publish(write, &write->io.result);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_server_write_step(void *data) {
    OpalServerWrite *write = data;
    OpalServerExchange *exchange = write->exchange;
    OpalTcpHandle *peer = exchange->peer;
    if (opal_async_cancel_requested()) {
        opal_server_write_drop(data);
        return OPAL_ASYNC_CANCELLED;
    }
    if (!write->header_length) {
        const char *error = opal_server_write_begin(write);
        if (error) return opal_server_write_finish(write, error);
    }
    if (!opal_tcp_live(peer) || (write->io.wait.events & (POLLERR | POLLNVAL)))
        return opal_server_write_finish(write, "TcpWriteError");
    int header = write->io.prefix_used < write->header_length;
    size_t *progress = header ? &write->io.prefix_used : &write->io.written;
    const unsigned char *bytes = header ? (unsigned char *)write->header : write->io.bytes->data;
    size_t count = (header ? write->header_length : write->body_length) - *progress;
    if (count > OPAL_TCP_CHUNK) count = OPAL_TCP_CHUNK;
    int flags = 0;
#ifdef MSG_NOSIGNAL
    flags = MSG_NOSIGNAL;
#endif
    ssize_t sent = opal_tcp_send(peer, bytes + *progress, count, flags);
    if (sent < 0 && errno == EINTR) return OPAL_ASYNC_YIELD;
    if (sent < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
        int32_t action = opal_io_wait(&write->io.wait, peer->fd, POLLOUT);
        if (action == OPAL_ASYNC_IO_WAIT) return action;
        return opal_server_write_finish(write, write->io.wait.error);
    }
    if (sent <= 0) return opal_server_write_finish(write, "TcpWriteError");
    exchange->committed = 1;
    *progress += (size_t)sent;
    if (write->io.prefix_used < write->header_length || write->io.written < write->body_length)
        return OPAL_ASYNC_YIELD;
    exchange->finished = 1;
    /* A rejection can race the remainder of an upload. Queue the FIN
     * behind the completed reply before lexical close discards unread
     * input; never wait for the rejected sender to finish its upload. */
    if (exchange->retire && peer->fd >= 0) (void)shutdown(peer->fd, SHUT_WR);
    return opal_server_write_finish(write, NULL);
}

OpalAsyncTask *opal_std_http_respond_options(OpalServerExchange *exchange, int32_t status,
        const char *media, OpalBytes *bytes, int32_t close, const char *allow) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalServerWrite), opal_server_write_step);
    OpalServerWrite *write = opal_async_frame(task);
    write->io.kind = OPAL_TCP_WRITE;
    opal_rc_inc(exchange);
    write->exchange = exchange;
    opal_rc_inc(bytes);
    write->io.bytes = bytes;
    write->status = status;
    write->close = close;
    /* Only a single validated method token can enter the Allow line. */
    size_t length = 0;
    while (length <= 32 && opal_http_token((unsigned char)allow[length])) ++length;
    if (length > 32 || allow[length]) write->status = 0;
    else if (length || status == 405)
        snprintf(write->allow, sizeof(write->allow), "Allow: %s\r\n", allow);
    /* Snapshot without retaining a literal from a reloadable image. Reject
     * non-ASCII, controls and oversized values instead of truncating. */
    size_t n = 0;
    while (n < sizeof(write->media) && media[n] >= 32 && media[n] <= 126) ++n;
    if (n < sizeof(write->media) && !media[n]) memcpy(write->media, media, n + 1);
    opal_async_set_cold_drop(task, opal_server_write_drop);
    return task;
}

OpalAsyncTask *opal_std_http_respond(OpalServerExchange *exchange, int32_t status,
                                    const char *media, OpalBytes *bytes) {
    return opal_std_http_respond_options(exchange, status, media, bytes, 0, "");
}
#endif
#endif
