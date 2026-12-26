#include "../runtime/opal_http_dispatch.h"

typedef struct {
    OpalTcpHandle *listener;
    int calls, fail, drops;
} HttpRun;

static int retired_responses;
static void http_retire_success(void *packet) {
    assert(!((OpalAsyncVoidResult *)packet)->error);
    ++retired_responses;
}

static void http_drop(void *data) {
    HttpRun *run = data;
    assert(!run->drops++);
}

static int32_t http_failure(void *data) {
    OpalAsyncVoidResult *packet = data;
    packet->error = "HandlerFailure";
    opal_async_publish(packet, packet);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *http_make(void *data, void *item) {
    HttpRun *run = data;
    OpalServerExchange *exchange = *(OpalServerExchange **)item;
    assert(!strcmp(exchange->method, "GET") && exchange->status == 1);
    assert(!strcmp(exchange->uri, run->calls ? "/second" : "/first"));
    ++run->calls;
    if (run->fail) return opal_async_new(sizeof(OpalAsyncVoidResult), http_failure);
    if (run->calls == 2) assert(!opal_std_tcp_stop_accepting(run->listener));
    OpalBytes *body = opal_bytes_try_storage(1, 1);
    *body->data = (unsigned char)('0' + run->calls);
    OpalAsyncTask *write = opal_std_http_respond(exchange, 200, "text/plain", body);
    opal_rc_dec(body);
    return write;
}

static void http_reject(void) {
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    HttpRun run = {.listener = listener};
    opal_async_drop_cold(opal_std_http_each(listener, 1, &run, http_make, http_drop, peer_dispose, 1));
    assert(run.drops == 1 && !run.calls && listener->fd >= 0);
    run.drops = 0;
    int reset = dial(listener->address);
    int vanished = dial(listener->address);
    int bad = dial(listener->address);
    const char malformed[] = "GET /first HTTP/1.1\r\nHost: a:bad\r\n\r\nGET /second HTTP/1.1\r\nHost: local\r\n\r\n";
    assert(write(vanished, malformed, sizeof(malformed) - 1) == sizeof(malformed) - 1);
    assert(write(bad, malformed, sizeof(malformed) - 1) == sizeof(malformed) - 1);
    int healthy = dial(listener->address);
    const char valid[] = "GET /first HTTP/1.1\r\nHost: a\r\n\r\nGET /second HTTP/1.1\r\nHost: a\r\n\r\n";
    assert(write(healthy, valid, sizeof(valid) - 1) == sizeof(valid) - 1);
    /* One permit forces both transport failures, then a full rejection,
     * before the healthy client can enter. No retry or replacement server. */
    fail_request_head = fail_rejection = 1;
    complete(opal_std_http_each(listener, 1, &run, http_make, http_drop, peer_dispose, 1), NULL);
    assert(!fail_request_head && !fail_rejection);
    close(reset);
    close(vanished);
    assert(run.drops == 1 && run.calls == 2 && !listener->clients);
    char actual[256];
    const char expected[] = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    assert(recv(bad, actual, sizeof(actual), MSG_WAITALL) == sizeof(expected) - 1);
    assert(!memcmp(actual, expected, sizeof(expected) - 1));
    close(bad);
    close(healthy);
    assert(!__opal_using_cleanup_tcp_close(listener));
}

static void http_dispatch(int fail) {
    OpalTcpHandle *listener = complete(opal_async_listen_http("127.0.0.1:0"), NULL);
    HttpRun run = {.listener = listener, .fail = fail};
    int stalled = dial(listener->address);
    assert(write(stalled, "GET ", 4) == 4);
    int healthy = dial(listener->address);
    const char input[] = "GET /first HTTP/1.1\r\nHost: local\r\n\r\nGET /second HTTP/1.1\r\nHost: local\r\n\r\n"
                         "GET /late HTTP/1.1\r\nHost: local\r\n\r\n";
    assert(write(healthy, input, sizeof(input)-1) == sizeof(input)-1);
    retired_responses = 0;
    OpalAsyncTask *job = opal_std_http_each(listener, 2, &run, http_make, http_drop, http_retire_success, 1);
    complete(job, fail ? "HandlerFailure" : NULL);
    assert(retired_responses == (fail ? 0 : 2));
    assert(run.calls == (fail ? 1 : 2) && run.drops == 1);
    assert(!listener->clients && !listener->active && !listener->peers);
    char buffer[512];
    assert(!recv(stalled, buffer, sizeof(buffer), 0));
    ssize_t n = recv(healthy, buffer, sizeof(buffer), MSG_WAITALL);
    const char expected[] = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 1\r\n\r\n1"
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 1\r\nConnection: close\r\n\r\n2";
    if (fail) assert(n == 0);
    else assert(n == sizeof(expected)-1 && !memcmp(buffer, expected, sizeof(expected)-1));
    close(healthy);
    close(stalled);
    assert(!__opal_using_cleanup_tcp_close(listener));
}
