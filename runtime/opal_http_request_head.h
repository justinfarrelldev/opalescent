/* Incremental HTTP/1.1 request framing. A line is parsed once, only
 * after CRLF, and the immutable original bytes remain available as headers.
 * No locale, NUL-terminated input, unbounded search or body allocation. */
#ifndef OPAL_HTTP_REQUEST_HEAD_H
#define OPAL_HTTP_REQUEST_HEAD_H
#include <arpa/inet.h>
#include <stddef.h>
#include <string.h>

enum {
    OPAL_REQUEST_HEAD_LIMIT = 32768, OPAL_REQUEST_BODY_LIMIT = 1024 * 1024,
    OPAL_REQUEST_FIELDS = 100, OPAL_REQUEST_TARGET = 8192
};
typedef struct {
    size_t length, start, method, target, fields_start, content;
    unsigned fields;
    int host, has_length, close;
    int has_transfer, transfer, has_expect, expect_continue, unsupported_expectation;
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

static int opal_head_hex(char c) {
    return (c >= '0' && c <= '9') || (c >= 'A' && c <= 'F') || (c >= 'a' && c <= 'f');
}

/* RFC 3986 unreserved / sub-delims, plus the caller's delimiters. */
static int opal_head_chars(const char *p, size_t n, const char *extra, int escapes) {
    for (size_t i = 0; i < n; ++i) {
        char c = p[i];
        if (c == '%' && escapes) {
            if (n - i < 3 || !opal_head_hex(p[i + 1]) || !opal_head_hex(p[i + 2])) return 0;
            i += 2;
        } else if (!c || !((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                   (c >= '0' && c <= '9') || strchr("-._~!$&'()*+,;=", c) || strchr(extra, c))) return 0;
    }
    return 1;
}

static int opal_head_literal(const char *p, size_t n) {
    if (!n) return 0;
    if (*p == 'v' || *p == 'V') {
        size_t i = 1;
        while (i < n && opal_head_hex(p[i])) ++i;
        return i > 1 && i + 1 < n && p[i] == '.' && opal_head_chars(p + i + 1, n - i - 1, ":", 0);
    }
    char address[INET6_ADDRSTRLEN];
    struct in6_addr parsed;
    if (n >= sizeof(address)) return 0;
    memcpy(address, p, n);
    address[n] = 0;
    return inet_pton(AF_INET6, address, &parsed) == 1;
}

static int opal_head_authority(const char *p, size_t n, int require_port) {
    if (!n) return 0;
    size_t i = 0;
    if (*p == '[') {
        while (i < n && p[i] != ']') ++i;
        if (i == n || !opal_head_literal(p + 1, i - 1)) return 0;
        ++i;
    } else {
        while (i < n && p[i] != ':') ++i;
        if (!i || !opal_head_chars(p, i, "", 1)) return 0;
    }
    if (i == n) return !require_port;
    if (p[i++] != ':' || (require_port && i == n)) return 0;
    unsigned long port = 0;
    for (; i < n; ++i) {
        if (p[i] < '0' || p[i] > '9') return 0;
        if (require_port) {
            port = port * 10 + (unsigned long)(p[i] - '0');
            if (port > 65535) return 0;
        }
    }
    return !require_port || port != 0;
}

/* Validate without normalizing the raw target. Absolute form uses the
 * target's authority, not Host, for any subsequent routing decision. */
static int opal_head_target(const char *line, size_t method, const char *p, size_t n) {
    if (!n) return 0;
    if (method == 7 && !memcmp(line, "CONNECT", 7)) return opal_head_authority(p, n, 1);
    if (*p == '*') return n == 1 && method == 7 && !memcmp(line, "OPTIONS", 7);
    size_t start = 0;
    if (*p != '/') {
        size_t prefix = n >= 7 && opal_head_equal(p, 7, "http://") ? 7 :
                        n >= 8 && opal_head_equal(p, 8, "https://") ? 8 : 0;
        if (!prefix) return 0;
        start = prefix;
        while (start < n && p[start] != '/' && p[start] != '?') ++start;
        if (!opal_head_authority(p + prefix, start - prefix, 0)) return 0;
    }
    return opal_head_chars(p + start, n - start, ":@/?", 1);
}

static int opal_head_request_line(OpalRequestHead *head, const char *line, size_t n) {
    size_t m = 0;
    while (m < n && opal_http_token((unsigned char)line[m])) ++m;
    if (!m || m > 32 || m >= n || line[m] != ' ') return 400;
    size_t first = m + 1, end = first;
    while (end < n && line[end] != ' ') ++end;
    if (!opal_head_target(line, m, line + first, end - first)) return 400;
    if (n - end != 9 || memcmp(line + end, " HTTP/1.1", 9)) return 400;
    if (end - first > OPAL_REQUEST_TARGET) return 414;
    head->method = m;
    head->target = end - first;
    head->fields_start = head->length;
    return 0;
}

static int opal_head_space(char c) { return c == ' ' || c == '\t'; }

/* Combine repeated field lines without allocating a concatenated list.
 * Return zero for empty elements, one for the supported token and minus
 * one for everything else, including two tokens on a single line. */
static int opal_head_single(const char *p, size_t n, const char *token) {
    size_t i = 0;
    while (i < n && (opal_head_space(p[i]) || p[i] == ',')) ++i;
    while (n > i && (opal_head_space(p[n-1]) || p[n-1] == ',')) --n;
    if (i == n) return 0;
    return opal_head_equal(p + i, n - i, token) ? 1 : -1;
}

static int opal_head_connection(OpalRequestHead *head, const char *p, size_t n) {
    size_t i = 0;
    while (i < n) {
        while (i < n && (opal_head_space(p[i]) || p[i] == ',')) ++i;
        if (i == n) break;
        size_t first = i;
        while (i < n && opal_http_token((unsigned char)p[i])) ++i;
        if (i == first) return 400;
        if (opal_head_equal(p + first, i - first, "close")) head->close = 1;
        while (i < n && opal_head_space(p[i])) ++i;
        if (i == n) return 0;
        if (p[i++] != ',') return 400;
    }
    return 0;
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
        if (head->host || memchr(p, ',', n) || !opal_head_authority(p, n, 0)) return 400;
        head->host = 1;
    } else if (opal_head_equal(line, key, "content-length")) {
        if (!n || head->has_length || head->has_transfer) return 400;
        head->has_length = 1;
        for (size_t i = 0; i < n; ++i) {
            if (p[i] < '0' || p[i] > '9') return 400;
            if (head->content <= OPAL_REQUEST_BODY_LIMIT)
                head->content = 10 * head->content + (size_t)(p[i] - '0');
        }
    } else if (opal_head_equal(line, key, "transfer-encoding")) {
        head->has_transfer = 1;
        int coding = opal_head_single(p, n, "chunked");
        if (head->has_length || coding < 0 || (coding && head->transfer)) return 400;
        if (coding) head->transfer = 1;
    } else if (opal_head_equal(line, key, "expect")) {
        head->has_expect = 1;
        int expectation = opal_head_single(p, n, "100-continue");
        if (expectation < 0 || (expectation && head->expect_continue)) head->unsupported_expectation = 1;
        else if (expectation) head->expect_continue = 1;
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
        if (!n) {
            if (!head->host || (head->has_transfer && !head->transfer)) return 400;
            if (head->unsupported_expectation || (head->has_expect && !head->expect_continue)) return 417;
            /* Syntax and framing errors take precedence over size. */
            return head->content > OPAL_REQUEST_BODY_LIMIT ? 413 : 1;
        }
        int error = head->start ? opal_head_field(head, line, n) : opal_head_request_line(head, line, n);
        if (error) return error;
        head->start = head->length;
    }
    return head->length == OPAL_REQUEST_HEAD_LIMIT ? 431 : 0;
}
#endif
