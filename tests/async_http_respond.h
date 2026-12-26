#include "../runtime/opal_http_respond.h"

static void server_response(int interrupt) {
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
