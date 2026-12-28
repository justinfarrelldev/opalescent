/* Feed with independently variable input and output windows. The decoder
 * must never advance into the next pipelined request or stall at a split. */
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "../runtime/opal_http_request_head.h"
#include "../runtime/opal_http_request_body.h"

static void roundtrip(const char *wire, size_t length, int chunked) {
    for (size_t input = 1; input <= length; ++input) {
        for (size_t output = 1; output <= 7; ++output) {
            OpalRequestBody body = {.chunked = chunked, .remaining = chunked ? 0 : 6, .limit = 6};
            unsigned char decoded[8] = {0};
            size_t offset = 0, total = 0;
            int status = 0;
            while (!status) {
                size_t available = length - offset, used, made;
                if (available > input) available = input;
                status = opal_body_feed(&body, wire + offset, available, &used,
                                        decoded + total, output, &made);
                assert(used <= available && made <= output && used);
                offset += used;
                total += made;
            }
            assert(status == 1 && total == 6 && offset == length - 4);
            assert(!memcmp(decoded, "a\0\xff\r\nb", 6));
            assert(!memcmp(wire + offset, "GET ", 4));
        }
    }
}

static void check(const char *wire, int expected) {
    OpalRequestBody body = {.chunked = 1, .limit = 8};
    unsigned char out[8];
    size_t used, made;
    int status = opal_body_feed(&body, wire, strlen(wire), &used, out, sizeof(out), &made);
    assert(status == expected && made <= 8 && used <= strlen(wire));
}

int main(void) {
    const char chunks[] = "2\r\na\0\r\n4\r\n\xff\r\nb\r\n0\r\n\r\nGET ";
    roundtrip(chunks, sizeof(chunks) - 1, 1);
    const char extensions[] = "2 \t; first \t= \t\"a\\\";=\t\\\x80\" \t;flag \t;next\r\na\0\r\n"
                              "4;name=token-v1 \t;flag\r\n\xff\r\nb\r\n0;last=\"\"\r\n\r\nGET ";
    roundtrip(extensions, sizeof(extensions) - 1, 1);
    roundtrip("a\0\xff\r\nbGET ", 10, 0);
    check("0\r\n\r\n", 1);
    check("8\r\n12345678\r\n0\r\n\r\n", 1);
    check("1\r\nx\r\n8\r\n", 413);
    check("FFFFFFFFFFFFFFFFF\r\n", 413);
    check("-1\r\n", 400);
    check("1;ext=foo\r\nx\r\n0\r\n\r\n", 1);
    check("0;\r\n\r\n", 400);
    check("0; =x\r\n\r\n", 400);
    check("0;name=\r\n\r\n", 400);
    check("0;name=two words\r\n\r\n", 400);
    check("0;name=\"quoted\"token\r\n\r\n", 400);
    check("0;name=\"unterminated\r\n\r\n", 400);
    check("0;name=\"raw\x7f\"\r\n\r\n", 400);
    check("0;name=\"escaped\\\x01\"\r\n\r\n", 400);
    check("0 \r\n\r\n", 400);
    check("0;name \r\n\r\n", 400);
    check("0;name=token \r\n\r\n", 400);
    check("0;name=\"quoted\" \r\n\r\n", 400);
    check("00000000000000000\r\n\r\n", 400);
    check("\r\n", 400);
    check("1\nx\n0\n\n", 400);
    check("1\r\nx!", 400);
    check("1\r\nx\r\n0\r\n\r", 0);
    check("0\r\nContent-Length: 2\r\n\r\n", 400);
    OpalRequestBody fixed = {.remaining = 7, .limit = 6};
    size_t used, made;
    assert(opal_body_feed(&fixed, NULL, 0, &used, NULL, 0, &made) == 413 && !used && !made);
    OpalRequestBody paused = {.chunked = 1, .limit = 8};
    assert(!opal_body_feed(&paused, "1\r\nx", 4, &used, NULL, 0, &made));
    assert(used == 3 && !made && !paused.total && paused.remaining == 1);
    OpalRequestBody framing = {.chunked = 1, .limit = 8, .framing = OPAL_REQUEST_HEAD_LIMIT};
    assert(opal_body_feed(&framing, "0", 1, &used, NULL, 0, &made) == 413);
    char bounded[OPAL_REQUEST_HEAD_LIMIT + 2];
    const size_t terminal = OPAL_REQUEST_HEAD_LIMIT - 4;
    memcpy(bounded, "0;x=", 4);
    memset(bounded + 4, 'a', terminal - 4);
    memcpy(bounded + terminal, "\r\n\r\n", 5);
    check(bounded, 1);
    memcpy(bounded + terminal, "a\r\n\r\n", 6);
    check(bounded, 413);
    puts("HTTP bodies: binary windows, chunk extensions, framing cap and pipelined boundary passed");
}
