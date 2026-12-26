/* Independent of the scheduler: every partition of the header and the first
 * buffered bytes must select exactly the same request boundary. */
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "../runtime/opal_http_request_head.h"

static void fragmented(void) {
    static const char request[] = "POST /echo?q=1 HTTP/1.1\r\nhOST: loopback\r\n"
        "X-Example: hello\tworld\r\nContent-Length:\t004 \r\n\r\n\0\xff\r\nGET /";
    size_t boundary = (size_t)(strstr(request, "\r\n\r\n") - request) + 4;
    for (size_t split = 0; split <= boundary; ++split) {
        OpalRequestHead head = {0};
        size_t used = 0;
        int status = opal_head_feed(&head, request, split, &used);
        assert(used == split);
        if (split < boundary) {
            assert(!status);
            status = opal_head_feed(&head, request + split, sizeof(request) - split, &used);
            assert(used == boundary - split);
        }
        assert(status == 1 && head.length == boundary && head.content == 4);
        assert(!memcmp(head.data, request, boundary));
        assert(head.method == 4 && head.target == 9);
    }
}

static void check(const char *request, size_t length, int expected) {
    OpalRequestHead head = {0};
    size_t used = 0;
    int status = 0;
    for (size_t i = 0; i < length && !status; ++i) {
        status = opal_head_feed(&head, request + i, 1, &used);
        assert(used == 1);
    }
    assert(status == expected);
}
#define CHECK(input, result) check(input, sizeof(input) - 1, result)
#define POST "POST /echo HTTP/1.1\r\nHost: local\r\n"

int main(void) {
    fragmented();
    CHECK(POST "\r\n", 1);
    CHECK(POST "Content-Length: 1048576\r\n\r\n", 1);
    CHECK(POST "Content-Length: 1048577\r\n\r\n", 413);
    CHECK(POST "Content-Length: 18446744073709551616\r\n\r\n", 413);
    CHECK(POST "Content-Length: 4\r\ncontent-length: 4\r\n\r\n", 400);
    CHECK(POST "Content-Length: +1\r\n\r\n", 400);
    CHECK(POST "Content-Length:\t\r\n\r\n", 400);
    CHECK(POST "Transfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n", 400);
    CHECK(POST "Content-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n", 400);
    CHECK(POST "Expect: other\r\n\r\n", 417);
    CHECK("GET / HTTP/1.1\r\nHost: local:abc\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nHost: [::1\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nHost: [:::]\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nHost: [::1]:8080\r\n\r\n", 1);
    CHECK("GET / HTTP/1.1\r\nHost: [v3.abc:def]\r\n\r\n", 1);
    CHECK("GET / HTTP/1.1\r\nHost: foo%20bar:42\r\n\r\n", 1);
    CHECK("GET / HTTP/1.1\r\nHost: :42\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nHost: a:b:c\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nHost: a%0Z\r\n\r\n", 400);
    CHECK("GET /% HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("GET /a%23?q=/a?b HTTP/1.1\r\nHost: local\r\n\r\n", 1);
    CHECK("GET http://local:80/a%3F?q=x HTTP/1.1\r\nHost: other\r\n\r\n", 1);
    CHECK("GET https://[::1]?q=%2f HTTP/1.1\r\nHost: local\r\n\r\n", 1);
    CHECK("GET http://bad:abc/ HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("GET http://user@local/ HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("GET http:/// HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("CONNECT local:443 HTTP/1.1\r\nHost: local\r\n\r\n", 1);
    CHECK("CONNECT local HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("CONNECT local:65536 HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("CONNECT local:00065535 HTTP/1.1\r\nHost: local\r\n\r\n", 1);
    CHECK("CONNECT local:0 HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("CONNECT local:18446744073709551617 HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nHost: one,two\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nExpect: unsupported\r\n\r\n", 400);
    CHECK(POST "Expect: other\r\nContent-Length: invalid\r\n\r\n", 400);
    CHECK(POST "Connection: close,\r\n\r\n", 1);
    CHECK(POST "Transfer-Encoding: , , chunked, chunked,\r\n\r\n", 400);
    CHECK(POST "Transfer-Encoding: , ,\r\n\r\n", 400);
    CHECK(POST "Transfer-Encoding: ,\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: ,\r\n\r\n", 1);
    CHECK(POST "Transfer-Encoding: ,\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n", 400);
    CHECK(POST "Transfer-Encoding: chunked\r\nTransfer-Encoding: ,\r\nTransfer-Encoding: chunked\r\n\r\n", 400);
    CHECK(POST "Expect: ,\r\nExpect: 100-continue\r\nExpect: ,\r\n\r\n", 1);
    CHECK(POST "Expect: ,\r\nExpect: ,\r\n\r\n", 417);
    CHECK(POST "Expect: unsupported\r\nExpect: ,\r\nExpect: 100-continue\r\n\r\n", 417);
    CHECK(POST "Expect: 100-continue, other\r\n\r\n", 417);
    char long_line[OPAL_REQUEST_TARGET + 64] = "GET /";
    memset(long_line + 5, 'a', OPAL_REQUEST_TARGET);
    strcpy(long_line + 5 + OPAL_REQUEST_TARGET, " HTTP/1.1\r\nHost: local\r\n\r\n");
    check(long_line, strlen(long_line), 414);
    long_line[OPAL_REQUEST_TARGET] = '#';
    check(long_line, strlen(long_line), 400);
    CHECK(POST "Content-Length: 18446744073709551616x\r\n\r\n", 400);
    CHECK(POST "Content-Length: 1048577\r\nTransfer-Encoding: chunked\r\n\r\n", 400);
    CHECK(POST "Transfer-Encoding: gzip\r\n\r\n", 400);
    CHECK(POST "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n", 400);
    const char chunked[] = POST "Expect: , 100-Continue,,\r\nConnection: , keep-alive,, CLOSE, \t,\r\n"
                                "Transfer-Encoding: ,\tchunked,\r\n\r\n0\r\n\r\n";
    OpalRequestHead parsed = {0};
    size_t used;
    assert(opal_head_feed(&parsed, chunked, sizeof(chunked), &used) == 1);
    assert(parsed.close && parsed.expect_continue && parsed.transfer && !parsed.has_length);
    assert(used == sizeof(chunked) - 6 && parsed.fields == 4);
    char many[1024] = POST;
    for (size_t i = 1; i < OPAL_REQUEST_FIELDS; ++i) strcat(many, "A:b\r\n");
    size_t end = strlen(many);
    strcpy(many + end, "\r\n");
    check(many, strlen(many), 1);
    strcpy(many + end, "A:b\r\n\r\n");
    check(many, strlen(many), 431);
    CHECK(POST "Host: second\r\n\r\n", 400);
    CHECK(POST "X: one\r\n two\r\n\r\n", 400);
    CHECK(POST "X : bad\r\n\r\n", 400);
    CHECK(POST "X: a\0b\r\n\r\n", 400);
    CHECK(POST "X: a\nb\r\n\r\n", 400);
    CHECK(POST "X: incomplete\r\n\r", 0);
    CHECK("GET / HTTP/1.1\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\r\nHost: \t\r\n\r\n", 400);
    CHECK("GET /bad#fragment HTTP/1.1\r\nHost: local\r\n\r\n", 400);
    CHECK("GET / HTTP/1.1\nHost: local\n\n", 400);
    CHECK("OPTIONS * HTTP/1.1\r\nHost: local\r\n\r\n", 1);
    char exact[OPAL_REQUEST_HEAD_LIMIT];
    memcpy(exact, POST "X:", sizeof(POST "X:") - 1);
    memset(exact + sizeof(POST "X:") - 1, 'a', sizeof(exact) - sizeof(POST "X:") + 1);
    check(exact, sizeof(exact), 431);
    memcpy(exact + sizeof(exact) - 4, "\r\n\r\n", 4);
    check(exact, sizeof(exact), 1);
    puts("HTTP request head: exact splits, binary tail, framing rejection and byte limits passed");
}
