#include "../runtime/opal_http_respond.h"

/* Real short writes: stop in a chunk prefix, data, suffix or terminator.
 * A truncated stream is never completed by the lexical close. */
static void streamed_response(int mode) {
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    int client = dial(listener->address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    OpalServerExchange *exchange = opal_server_exchange(peer);
    const char request[] = "GET / HTTP/1.1\r\nHost: x\r\n\r\n";
    assert(write(client, request, sizeof(request)-1) == sizeof(request)-1);
    complete(opal_server_next(exchange), NULL);
    opal_async_drop_cold(opal_std_http_begin_response(exchange, 200, "text/plain"));
    complete(opal_std_http_begin_response(exchange, 204, "text/plain"), "InvalidHttpResponseError");
    assert(!exchange->committed);
    void *writer = complete(opal_std_http_begin_response(exchange, 200, "text/plain"), NULL);
    assert(writer && exchange->committed && !exchange->finished && !peer->active);
    OpalBytes *bytes = opal_bytes_try_storage(4, 1);
    memcpy(bytes->data, "A\0\xffZ", 4);
    complete(opal_std_http_respond(exchange, 200, "text/plain", bytes), "HttpResponseCommittedError");
    opal_async_drop_cold(opal_std_http_write_bytes(writer, bytes));
    OpalAsyncTask *chunk = opal_std_http_write_bytes(writer, bytes);
    if (mode == 0 || mode >= 4) complete(chunk, NULL);
    if (!mode) {
        assert(exchange->response_bytes == 4);
        OpalBytes *oversized = opal_bytes_try_storage(OPAL_REQUEST_BODY_LIMIT - 3, 1);
        assert(oversized);
        complete(opal_std_http_write_bytes(writer, oversized), "HttpResponseSizeError");
        opal_rc_dec(oversized);
        assert(exchange->response_bytes == 4 && !peer->active && exchange->writer_open);
        complete(opal_std_http_finish(writer), NULL);
        complete(opal_std_http_finish(writer), "HttpResponseCommittedError");
        complete(opal_std_http_write_bytes(writer, bytes), "HttpResponseCommittedError");
        assert(exchange->finished && !exchange->retire);
    } else if (mode < 5) {
        OpalAsyncTask *job = mode == 4 ? opal_std_http_finish(writer) : chunk;
        OpalAsyncQueue queue = {0};
        opal_running_queue = &queue;
        int steps = mode == 4 ? 1 : mode == 3 ? 5 : mode == 2 ? 3 : 1;
        for (int i = 0; i < steps; ++i) {
            if (mode == 3 && i == 4) split_suffix = 1;
            opal_async_schedule(&queue, job);
            opal_current_task = opal_async_take_ready(&queue);
            assert(opal_async_dispatch(job) == OPAL_ASYNC_YIELD);
            opal_current_task = NULL;
        }
        if (mode == 3) assert(((OpalServerWrite *)opal_async_frame(job))->suffix_used == 1);
        opal_async_schedule(&queue, job);
        opal_async_request_stop(job);
        opal_async_drain(&queue);
        assert(job->cancelled && peer->fd < 0 && !peer->active);
        opal_async_release(job);
        opal_running_queue = NULL;
    }
    opal_rc_dec(bytes);
    __opal_using_cleanup_http_abort(writer);
    if (mode) assert(exchange->retire && !exchange->finished && peer->fd < 0);
    opal_rc_dec(exchange);
    assert(!__opal_using_cleanup_tcp_close(peer));
    assert(!__opal_using_cleanup_tcp_close(listener));
    const char expected[] = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nA\0\xffZ\r\n0\r\n\r\n";
    const size_t progress[] = {14, 2, 5, 8, 11, 9};
    char actual[512];
    size_t n = sizeof(expected) - 1 - 14 + progress[mode];
    assert(recv(client, actual, sizeof(actual), MSG_WAITALL) == (ssize_t)n);
    assert(!memcmp(actual, expected, n));
    close(client);
}

/* The acquired writer owns a single lexical share, including for HEAD.
 * Finishing HEAD must not send even an empty chunk terminator. */
static void streamed_head(void) {
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    int client = dial(listener->address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    OpalServerExchange *exchange = opal_server_exchange(peer);
    const char request[] = "HEAD / HTTP/1.1\r\nHost: x\r\n\r\n";
    assert(write(client, request, sizeof(request)-1) == sizeof(request)-1);
    complete(opal_server_next(exchange), NULL);
    void *writer = complete(opal_std_http_begin_response(exchange, 200, "text/plain"), NULL);
    OpalBytes *body = opal_bytes_try_storage(3, 1);
    assert(body);
    memcpy(body->data, "abc", 3);
    complete(opal_std_http_write_bytes(writer, body), NULL);
    opal_rc_dec(body);
    complete(opal_std_http_finish(writer), NULL);
    __opal_using_cleanup_http_abort(writer);
    assert(exchange->finished && !exchange->writer_open && !exchange->retire);
    opal_rc_dec(exchange);
    assert(!__opal_using_cleanup_tcp_close(peer));
    assert(!__opal_using_cleanup_tcp_close(listener));
    const char expected[] = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n";
    char actual[512];
    assert(recv(client, actual, sizeof(actual), MSG_WAITALL) == sizeof(expected)-1);
    assert(!memcmp(actual, expected, sizeof(expected)-1));
    assert(!close(client));
}

static void server_response(int interrupt) {
    if (!interrupt) streamed_head();
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    int client = dial(listener->address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    OpalServerExchange *exchange = opal_server_exchange(peer);
    const char request[] = "GET /a HTTP/1.1\r\nHost: a\r\n\r\nHEAD /b HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";
    assert(write(client, request, sizeof(request) - 1) == sizeof(request) - 1);
    complete(opal_server_next(exchange), NULL);
    OpalBytes *bytes = opal_bytes_try_storage(4, 1);
    memcpy(bytes->data, "A\0\xffZ", 4);
    opal_async_drop_cold(opal_std_http_respond(exchange, 200, "text/plain", bytes));
    complete(opal_std_http_respond(exchange, 99, "text/plain", bytes), "InvalidHttpResponseError");
    complete(opal_std_http_respond(exchange, 204, "text/plain", bytes), "InvalidHttpResponseError");
    complete(opal_std_http_respond(exchange, 200, "text/plain\r\nFoo: bar", bytes), "InvalidHttpResponseError");
    complete(opal_std_http_respond_options(exchange, 405, "text/plain", bytes, 1, "POST\r\nX: y"),
             "InvalidHttpResponseError");
    assert(!exchange->committed && !peer->active && !exchange->retire);
    char media[] = "application/octet-stream";
    OpalAsyncTask *send_body = opal_std_http_respond(exchange, 200, media, bytes);
    media[0] = 'X';
    sends = 0;
    if (interrupt) {
        OpalAsyncQueue queue = {0};
        opal_running_queue = &queue;
        opal_async_schedule(&queue, send_body);
        opal_current_task = opal_async_take_ready(&queue);
        assert(opal_async_dispatch(send_body) == OPAL_ASYNC_YIELD);
        assert(exchange->committed && !exchange->finished);
        OpalServerWrite *op = opal_async_frame(send_body);
        if (interrupt == 2) {
            while (op->io.written == 0) {
                opal_async_schedule(&queue, send_body);
                opal_current_task = opal_async_take_ready(&queue);
                assert(opal_async_dispatch(send_body) == OPAL_ASYNC_YIELD);
            }
            assert(op->io.written == 2);
        }
        opal_current_task = NULL;
        opal_async_schedule(&queue, send_body);
        opal_async_request_stop(send_body);
        opal_async_drain(&queue);
        assert(send_body->cancelled && peer->fd < 0 && !peer->active);
        opal_async_release(send_body);
        opal_running_queue = NULL;
    } else {
        complete(send_body, NULL);
        assert(exchange->committed && exchange->finished && !exchange->retire);
    }
    complete(opal_std_http_respond(exchange, 200, "text/plain", bytes), "HttpResponseCommittedError");
    if (!interrupt) {
        opal_server_reset(exchange);
        complete(opal_server_next(exchange), NULL);
        OpalAsyncTask *head = opal_std_http_respond(exchange, 404, "text/plain", bytes);
        opal_rc_dec(bytes);
        complete(head, NULL);
        assert(exchange->retire && exchange->finished);
    } else opal_rc_dec(bytes);
    opal_rc_dec(exchange);
    assert(!__opal_using_cleanup_tcp_close(peer));
    assert(!__opal_using_cleanup_tcp_close(listener));
    const char expected[] = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 4\r\n\r\nA\0\xffZ"
        "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\n";
    size_t n = interrupt ? 2 : sizeof(expected) - 1;
    if (interrupt == 2) n += (size_t)(strstr(expected, "\r\n\r\n") - expected) + 4;
    char buffer[512];
    assert(recv(client, buffer, sizeof(buffer), MSG_WAITALL) == (ssize_t)n);
    assert(!memcmp(buffer, expected, n));
    close(client);
}
