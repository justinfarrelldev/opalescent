/* Incremental HTTP/1.1 request framing. A line is parsed once, only
 * after CRLF, and the immutable original bytes remain available as headers.
 * No locale, NUL-terminated input, unbounded search or body allocation. */
#ifndef OPAL_HTTP_REQUEST_HEAD_H
#define OPAL_HTTP_REQUEST_HEAD_H
#include <stddef.h>
#include <string.h>

enum {
    OPAL_REQUEST_HEAD_LIMIT = 32768, OPAL_REQUEST_BODY_LIMIT = 1024 * 1024,
    OPAL_REQUEST_FIELDS = 100, OPAL_REQUEST_TARGET = 8192
};
typedef struct {
    size_t length, start, method, target, fields_start, content;
    unsigned fields;
    int host, has_length, transfer, expect_continue, close;
    char data[OPAL_REQUEST_HEAD_LIMIT];
} OpalRequestHead;

static int opal_http_token(unsigned char c) {
    return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') ||
           (c >= 'A' && c <= 'Z') || (c && strchr("!#$%&'*+-.^_`|~", c));
}

/* The expected keyword is a short lower-case ASCII literal. */
static int opal_head_equal(const char *p, size_t n, const char *keyword) {
    if (n != strlen(keyword)) return 0;
    for (size_t i = 0; i < n; ++i) {
        char c = p[i];
        if (c >= 'A' && c <= 'Z') c = (char)(c + ('a' - 'A'));
        if (c != keyword[i]) return 0;
    }
    return 1;
}

static int opal_head_request_line(OpalRequestHead *head, const char *line, size_t n) {
    size_t m = 0;
    while (m < n && opal_http_token((unsigned char)line[m])) ++m;
    if (!m || m > 32 || m >= n || line[m] != ' ') return 400;
    size_t first = m + 1, end = first;
    while (end < n && line[end] != ' ') {
        unsigned char c = (unsigned char)line[end++];
        if (c <= 32 || c >= 127 || c == '#' || c == '\\') return 400;
    }
    if (end - first > OPAL_REQUEST_TARGET) return 414;
    if (first == end || (line[first] != '/' && !(end == first + 1 && line[first] == '*' &&
        m == 7 && !memcmp(line, "OPTIONS", 7)))) return 400;
    if (n - end != 9 || memcmp(line + end, " HTTP/1.1", 9)) return 400;
    head->method = m;
    head->target = end - first;
    head->fields_start = head->length;
    return 0;
}

static int opal_head_space(char c) { return c == ' ' || c == '\t'; }

static int opal_head_connection(OpalRequestHead *head, const char *p, size_t n) {
    size_t i = 0;
    do {
        while (i < n && opal_head_space(p[i])) ++i;
        size_t first = i;
        while (i < n && opal_http_token((unsigned char)p[i])) ++i;
        if (i == first) return 400;
        if (opal_head_equal(p + first, i - first, "close")) head->close = 1;
        while (i < n && opal_head_space(p[i])) ++i;
        if (i == n) return 0;
        if (p[i++] != ',') return 400;
    } while (i < n);
    return 400;
}

static int opal_head_field(OpalRequestHead *head, const char *line, size_t n) {
    if (++head->fields > OPAL_REQUEST_FIELDS) return 431;
    size_t key = 0;
    while (key < n && opal_http_token((unsigned char)line[key])) ++key;
    if (!key || key == n || line[key] != ':') return 400;
    size_t start = key + 1;
    while (start < n && opal_head_space(line[start])) ++start;
    while (n > start && opal_head_space(line[n - 1])) --n;
    const char *p = line + start;
    n -= start;
    if (opal_head_equal(line, key, "host")) {
        if (head->host || !n) return 400;
        for (size_t i = 0; i < n; ++i) {
            if ((unsigned char)p[i] <= 32 || (unsigned char)p[i] >= 127 ||
                strchr(",/@?#\\", p[i])) return 400;
        }
        head->host = 1;
    } else if (opal_head_equal(line, key, "content-length")) {
        if (!n || head->has_length || head->transfer) return 400;
        head->has_length = 1;
        for (size_t i = 0; i < n; ++i) {
            if (p[i] < '0' || p[i] > '9') return 400;
            head->content = 10 * head->content + (size_t)(p[i] - '0');
            if (head->content > OPAL_REQUEST_BODY_LIMIT) return 413;
        }
    } else if (opal_head_equal(line, key, "transfer-encoding")) {
        if (head->has_length || head->transfer || !opal_head_equal(p, n, "chunked")) return 400;
        head->transfer = 1;
    } else if (opal_head_equal(line, key, "expect")) {
        if (head->expect_continue || !opal_head_equal(p, n, "100-continue")) return 417;
        head->expect_continue = 1;
    } else if (opal_head_equal(line, key, "connection")) {
        return opal_head_connection(head, p, n);
    }
    return 0;
}

/* Return 0 for a prefix, 1 for a complete head, or a terminal 4xx status.
 * The caller must stop feeding on either terminal result. */
static int opal_head_feed(OpalRequestHead *head, const char *data, size_t size, size_t *used) {
    *used = 0;
    while (*used < size) {
        if (head->length >= OPAL_REQUEST_HEAD_LIMIT) return 431;
        unsigned char c = (unsigned char)data[(*used)++];
        int cr = head->length && head->data[head->length - 1] == '\r';
        if (cr != (c == '\n') || c == 127 || (c < 32 && c != '\t' && c != '\r' && c != '\n')) return 400;
        head->data[head->length++] = (char)c;
        if (c != '\n') continue;
        const char *line = head->data + head->start;
        size_t n = head->length - head->start - 2;
        if (!n) return head->host ? 1 : 400;
        int error = head->start ? opal_head_field(head, line, n) : opal_head_request_line(head, line, n);
        if (error) return error;
        head->start = head->length;
    }
    return head->length == OPAL_REQUEST_HEAD_LIMIT ? 431 : 0;
}
#endif
