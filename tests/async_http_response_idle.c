/* Separately linked server probe. No peer reads until both writes retire. */
#include <assert.h>

static OpalAsyncTask *start_response(int *peer_fd, OpalServerExchange **out,
                                     OpalBytes *payload, int streaming) {
    int fds[2];
    int buffer = 4096;
    assert(!socketpair(AF_UNIX, SOCK_STREAM, 0, fds));
    assert(!setsockopt(fds[0], SOL_SOCKET, SO_SNDBUF, &buffer, sizeof(buffer)));
    assert(opal_tcp_configure(fds[0]));
    OpalTcpOperation adopted = {0};
    assert(!opal_tcp_adopt(&adopted, fds[0], NULL));
    OpalServerExchange *exchange = opal_server_exchange(adopted.result.value);
    opal_rc_dec(adopted.result.value);
    assert(exchange);
    exchange->consumed = 1;
    *out = exchange;
    *peer_fd = fds[1];
    if (!streaming) return opal_std_http_respond(exchange, 200, "text/plain", payload);
    OpalAsyncTask *begin = opal_std_http_begin_response(exchange, 200, "text/plain");
    opal_async_run(begin);
    OpalAsyncVoidResult *packet = opal_async_take(begin);
    assert(!packet->error && packet->value == exchange && exchange->writer_open);
    opal_async_release(begin);
    return opal_std_http_write_bytes(exchange, payload);
}

static void check_response(OpalAsyncTask *task, OpalServerExchange *exchange,
                           int peer_fd, const char *prefix) {
    OpalAsyncVoidResult *packet = opal_async_take(task);
    assert(packet->error && !strcmp(packet->error, "TcpWriteError"));
    FsStringResult cause = error_cause(packet->error);
    assert(!cause.error && !strcmp(cause.value, "TimeoutError"));
    opal_string_release(cause.value);
    opal_string_release((char *)packet->error);
    opal_async_release(task);
    assert(exchange->committed && exchange->retire && !exchange->finished && !exchange->writer_open);
    assert(exchange->peer->fd < 0 && !exchange->peer->active);
    opal_rc_dec(exchange);

    size_t total = 0, prefix_size = strlen(prefix);
    char wire[1024];
    ssize_t n;
    while ((n = recv(peer_fd, wire, sizeof(wire), MSG_DONTWAIT)) > 0) {
        for (ssize_t i = 0; i < n; ++i, ++total)
            assert(wire[i] == (total < prefix_size ? prefix[total] : 'x'));
    }
    assert(n == 0 && total > prefix_size && total < prefix_size + OPAL_REQUEST_BODY_LIMIT);
    assert(!close(peer_fd));
}

int __wrap_main(void) {
    OpalBytes *payload = opal_bytes_try_storage(OPAL_REQUEST_BODY_LIMIT, 1);
    assert(payload);
    memset(payload->data, 'x', payload->length);
    int buffered_fd, chunked_fd;
    OpalServerExchange *buffered, *chunked;
    OpalAsyncTask *buffered_write = start_response(&buffered_fd, &buffered, payload, 0);
    OpalAsyncTask *chunked_write = start_response(&chunked_fd, &chunked, payload, 1);
    opal_rc_dec(payload);
    OpalAsyncQueue queue = {0};
    opal_async_schedule(&queue, buffered_write);
    opal_async_schedule(&queue, chunked_write);
    opal_async_drain(&queue);
    check_response(buffered_write, buffered, buffered_fd,
                   "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 1048576\r\n\r\n");
    check_response(chunked_write, chunked, chunked_fd,
                   "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n100000\r\n");
    __opal_using_cleanup_http_abort(chunked); /* Lexical writer's remaining share. */
    puts("HTTP responses: stalled buffered and chunked writes report TimeoutError and close after commitment");
    return 0;
}
