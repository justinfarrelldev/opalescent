/* One real socket, many exchanges. Body bytes may already be in the head
 * buffer; only the decoder decides where the next request can begin. */
#include "../runtime/opal_http_request_head.h"
#include "../runtime/opal_http_request_body.h"
#include "../runtime/opal_http_exchange.h"
#include "../runtime/opal_http_respond.h"

static void stop_exchange(int body, int cancel) {
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    int client = dial(listener->address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    OpalServerExchange *exchange = opal_server_exchange(peer);
    const char head[] = "POST / HTTP/1.1\r\nHost: local\r\nContent-Length: 4\r\n\r\nx";
    size_t size = body ? sizeof(head) - 1 : 4;
    assert(write(client, head, size) == (ssize_t)size);
    if (body) complete(opal_server_next(exchange), NULL);
    OpalAsyncTask *read;
    int streaming = body == 2;
    if (streaming) {
        OpalBytes *prefix = complete(opal_std_http_pull(exchange, 1), NULL);
        assert(prefix->length == 1 && prefix->data[0] == 'x');
        opal_rc_dec(prefix);
        assert(!peer->active && exchange->decoder.total == 1 && !exchange->consumed);
        read = opal_std_http_pull(exchange, 0);
    } else read = body ? opal_std_http_read_all(exchange, 4) : opal_server_next(exchange);
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    opal_async_schedule(&queue, read);
    opal_current_task = opal_async_take_ready(&queue);
    if (!streaming) {
        assert(opal_async_dispatch(read) == OPAL_ASYNC_YIELD);
        opal_async_schedule(&queue, read);
        opal_current_task = opal_async_take_ready(&queue);
    }
    /* Header reads register directly. Admitted body reads park through an
     * idle deadline and its readiness child. Stop at the actual I/O ticket. */
    if (body) {
        for (unsigned i = 0; i < 2; ++i) {
            OpalAsyncTask *parent = opal_current_task;
            assert(opal_async_dispatch(parent) == OPAL_ASYNC_WAIT);
            opal_scope_park(&queue, parent);
            opal_current_task = opal_async_take_ready(&queue);
            assert(opal_current_task && opal_current_task == parent->child);
        }
    }
    assert(opal_async_dispatch(opal_current_task) == OPAL_ASYNC_IO_WAIT);
    assert(peer->active == read);
    OpalAsyncTicket ticket = opal_current_task->registration;
    assert(opal_async_lookup(&queue, ticket));
    opal_current_task = NULL;
    if (cancel) opal_async_request_stop(read);
    else assert(!opal_std_tcp_stop_accepting(listener));
    if (body && !cancel) {
        assert(opal_async_lookup(&queue, ticket));
        const char tail[] = "yz!GET /late HTTP/1.1\r\nHost: local\r\n\r\n";
        assert(write(client, tail, sizeof(tail)-1) == sizeof(tail)-1);
    } else assert(!opal_async_lookup(&queue, ticket));
    opal_async_drain(&queue);
    assert(!peer->active && !queue.io);
    if (cancel) assert(read->cancelled && !read->result);
    else {
        OpalAsyncVoidResult *result = opal_async_take(read);
        assert(!result->error);
        if (body) {
            OpalBytes *bytes = result->value;
            assert(bytes && bytes->length == 4 && !memcmp(bytes->data, "xyz!", 4));
            opal_running_queue = NULL;
            complete(opal_std_http_respond(exchange, 200, "text/plain", bytes), NULL);
            opal_rc_dec(bytes);
            const char reply[] = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\nxyz!";
            char actual[sizeof(reply)-1];
            assert(recv(client, actual, sizeof(actual), MSG_WAITALL) == sizeof(actual));
            assert(!memcmp(actual, reply, sizeof(actual)) && exchange->finished);
        } else assert(!result->value && exchange->status == 0);
    }
    assert(exchange->retire);
    opal_async_release(read);
    opal_running_queue = NULL;
    opal_rc_dec(exchange);
    assert(!__opal_using_cleanup_tcp_close(peer));
    assert(!__opal_using_cleanup_tcp_close(listener));
    assert(!close(client));
}

static void stop_interim(int cancel) {
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    int client = dial(listener->address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    OpalServerExchange *exchange = opal_server_exchange(peer);
    const char head[] = "POST / HTTP/1.1\r\nHost: local\r\nContent-Length: 4\r\nExpect: 100-continue\r\n\r\n";
    assert(write(client, head, sizeof(head)-1) == sizeof(head)-1);
    complete(opal_server_next(exchange), NULL);
    OpalAsyncTask *read = opal_std_http_read_all(exchange, 4);
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    opal_async_schedule(&queue, read);
    opal_current_task = opal_async_take_ready(&queue);
    sends = 0;
    assert(opal_async_dispatch(read) == OPAL_ASYNC_YIELD && sends == 1);
    opal_current_task = NULL;
    opal_async_schedule(&queue, read);
    if (cancel) opal_async_request_stop(read);
    else ((OpalServerRead *)opal_async_frame(read))->io.wait.events = POLLERR;
    opal_async_drain(&queue);
    if (cancel) assert(read->cancelled && !read->result);
    else {
        OpalAsyncVoidResult *result = opal_async_take(read);
        assert(!strcmp(result->error, "TcpWriteError"));
    }
    assert(exchange->retire && peer->fd < 0 && !peer->active);
    char bytes[16];
    assert(recv(client, bytes, sizeof(bytes), MSG_WAITALL) == 2 && !memcmp(bytes, "HT", 2));
    opal_async_release(read);
    opal_running_queue = NULL;
    opal_rc_dec(exchange);
    assert(!__opal_using_cleanup_tcp_close(peer));
    assert(!__opal_using_cleanup_tcp_close(listener));
    assert(!close(client));
}

static void exchange_reads(void) {
    for (int i = 0; i < 4; ++i) stop_exchange(i & 1, i >> 1);
    stop_exchange(2, 1); /* Stop the second pull, not a buffered read. */
    stop_interim(0);
    stop_interim(1);
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    int client = dial(listener->address);
    OpalTcpHandle *peer = complete(opal_std_tcp_accept(listener), NULL);
    OpalServerExchange *exchange = opal_server_exchange(peer);
    assert(exchange);
    const char requests[] = "GET / HTTP/1.1\r\nHost: test\r\n\r\n"
        "POST / HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        "POST /echo HTTP/1.1\r\nHost: test\r\nContent-Length: 4\r\n\r\na\0\xffz"
        "PUT /two HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n2\r\ncd\r\n0\r\n\r\n"
        "POST /partial HTTP/1.1\r\nHost: test\r\nContent-Length: 5\r\n\r\nabc";
    assert(write(client, requests, sizeof(requests)-1) == sizeof(requests)-1);
    assert(!shutdown(client, SHUT_WR));
    for (int i = 0; i < 2; ++i) {
        complete(opal_server_next(exchange), NULL);
        OpalBytes *empty = complete(opal_std_http_read_all(exchange, 0), NULL);
        assert(empty && !empty->length && exchange->consumed);
        opal_rc_dec(empty);
        opal_server_reset(exchange);
    }
    complete(opal_server_next(exchange), NULL);
    assert(exchange->status == 1 && !strcmp(exchange->method, "POST") && !strcmp(exchange->uri, "/echo"));
    assert(!memcmp(exchange->headers->data, "Host: test", 10));
    OpalAsyncTask *cold = opal_std_http_read_all(exchange, 1);
    opal_async_drop_cold(cold);
    OpalBytes *body = complete(opal_std_http_read_all(exchange, 4), NULL);
    assert(body->length == 4 && !memcmp(body->data, "a\0\xffz", 4));
    opal_rc_dec(body);
    complete(opal_std_http_read_all(exchange, 4), "HttpBodyConsumedError");
    opal_server_reset(exchange);
    complete(opal_server_next(exchange), NULL);
    assert(exchange->status == 1 && !strcmp(exchange->method, "PUT") && !strcmp(exchange->uri, "/two"));
    body = complete(opal_std_http_read_all(exchange, 4), NULL);
    assert(body->length == 4 && !memcmp(body->data, "abcd", 4));
    opal_rc_dec(body);
    opal_server_reset(exchange);
    complete(opal_server_next(exchange), NULL);
    assert(!strcmp(exchange->uri, "/partial"));
    complete(opal_std_http_read_all(exchange, 5), "HttpIncompleteBodyError");
    assert(exchange->retire && !peer->active);
    opal_rc_dec(exchange);
    assert(!__opal_using_cleanup_tcp_close(peer));
    assert(!__opal_using_cleanup_tcp_close(listener));
    assert(!close(client));
}
