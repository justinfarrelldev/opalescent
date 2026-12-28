/* One decoder for a streaming pull and a bounded read_all. The caller
 * lends the output window; neither window is retained across suspension. */
#ifndef OPAL_HTTP_REQUEST_BODY_H
#define OPAL_HTTP_REQUEST_BODY_H
#include <stddef.h>
#include <string.h>

typedef enum {
    OPAL_CHUNK_SIZE, OPAL_CHUNK_EXT_SEPARATOR, OPAL_CHUNK_EXT_NAME_START,
    OPAL_CHUNK_EXT_NAME, OPAL_CHUNK_EXT_NAME_BWS, OPAL_CHUNK_EXT_VALUE_START,
    OPAL_CHUNK_EXT_TOKEN, OPAL_CHUNK_EXT_QUOTED, OPAL_CHUNK_EXT_ESCAPE,
    OPAL_CHUNK_EXT_AFTER_QUOTE, OPAL_CHUNK_SIZE_LF, OPAL_CHUNK_DATA, OPAL_CHUNK_CR,
    OPAL_CHUNK_LF, OPAL_CHUNK_END_CR, OPAL_CHUNK_END_LF, OPAL_CHUNK_DONE
} OpalChunkPhase;

typedef struct {
    int chunked;
    OpalChunkPhase phase;
    size_t limit, total, remaining, framing, digits;
} OpalRequestBody;

static int opal_chunk_digit(unsigned char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static int opal_chunk_bws(unsigned char c) { return c == ' ' || c == '\t'; }

/* BWS in a chunk extension precedes a semicolon or equals sign. It
 * cannot introduce an otherwise empty suffix before CRLF. */
static int opal_chunk_ext_end(OpalRequestBody *body, unsigned char c) {
    if (c == '\r') body->phase = OPAL_CHUNK_SIZE_LF;
    else if (c == ';') body->phase = OPAL_CHUNK_EXT_NAME_START;
    else if (opal_chunk_bws(c)) body->phase = OPAL_CHUNK_EXT_SEPARATOR;
    else return 400;
    return 0;
}

static int opal_chunk_quote_byte(unsigned char c) {
    return c == '\t' || (c >= ' ' && c != 0x7f);
}

/* RFC 9112 chunk extensions have no local semantics. Validate them without
 * storing them, including on the last chunk, within the same framing cap.
 * Trailers are not supported; require the empty line immediately after it. */
static int opal_chunk_frame(OpalRequestBody *body, unsigned char c) {
    if (++body->framing > OPAL_REQUEST_HEAD_LIMIT) return 413;
    switch (body->phase) {
        case OPAL_CHUNK_SIZE: {
            int digit = opal_chunk_digit(c);
            if (digit < 0) return body->digits ? opal_chunk_ext_end(body, c) : 400;
            if (++body->digits > 16) return 400;
            /* Remaining is always bounded by the 1 MiB server cap. */
            body->remaining = body->remaining * 16 + (size_t)digit;
            if (body->remaining > body->limit - body->total) return 413;
            break;
        }
        case OPAL_CHUNK_EXT_SEPARATOR:
        case OPAL_CHUNK_EXT_NAME_BWS:
            if (opal_chunk_bws(c)) break;
            if (c == ';') body->phase = OPAL_CHUNK_EXT_NAME_START;
            else if (c == '=' && body->phase == OPAL_CHUNK_EXT_NAME_BWS)
                body->phase = OPAL_CHUNK_EXT_VALUE_START;
            else return 400;
            break;
        case OPAL_CHUNK_EXT_NAME_START:
            if (opal_chunk_bws(c)) break;
            if (!opal_http_token(c)) return 400;
            body->phase = OPAL_CHUNK_EXT_NAME;
            break;
        case OPAL_CHUNK_EXT_NAME:
            if (opal_http_token(c)) break;
            if (c == '=') body->phase = OPAL_CHUNK_EXT_VALUE_START;
            else if (opal_chunk_bws(c)) body->phase = OPAL_CHUNK_EXT_NAME_BWS;
            else return opal_chunk_ext_end(body, c);
            break;
        case OPAL_CHUNK_EXT_VALUE_START:
            if (opal_chunk_bws(c)) break;
            if (c == '"') body->phase = OPAL_CHUNK_EXT_QUOTED;
            else if (opal_http_token(c)) body->phase = OPAL_CHUNK_EXT_TOKEN;
            else return 400;
            break;
        case OPAL_CHUNK_EXT_TOKEN:
            if (opal_http_token(c)) break;
            return opal_chunk_ext_end(body, c);
        case OPAL_CHUNK_EXT_QUOTED:
            if (c == '"') body->phase = OPAL_CHUNK_EXT_AFTER_QUOTE;
            else if (c == '\\') body->phase = OPAL_CHUNK_EXT_ESCAPE;
            else if (!opal_chunk_quote_byte(c)) return 400;
            break;
        case OPAL_CHUNK_EXT_ESCAPE:
            if (!opal_chunk_quote_byte(c)) return 400;
            body->phase = OPAL_CHUNK_EXT_QUOTED;
            break;
        case OPAL_CHUNK_EXT_AFTER_QUOTE:
            return opal_chunk_ext_end(body, c);
        case OPAL_CHUNK_SIZE_LF:
            if (c != '\n') return 400;
            body->phase = body->remaining ? OPAL_CHUNK_DATA : OPAL_CHUNK_END_CR;
            break;
        case OPAL_CHUNK_CR:
            if (c != '\r') return 400;
            body->phase = OPAL_CHUNK_LF;
            break;
        case OPAL_CHUNK_LF:
            if (c != '\n') return 400;
            body->digits = 0;
            body->phase = OPAL_CHUNK_SIZE;
            break;
        case OPAL_CHUNK_END_CR:
            if (c != '\r') return 400;
            body->phase = OPAL_CHUNK_END_LF;
            break;
        case OPAL_CHUNK_END_LF:
            if (c != '\n') return 400;
            body->phase = OPAL_CHUNK_DONE;
            return 1;
        default: return 400;
    }
    return 0;
}

/* 0 = needs input or output space, 1 = verified end, 4xx = terminal error.
 * Never publish a read_all prefix until the decoder reaches verified end.
 * A full window can still consume the final chunk terminators. */
static int opal_body_feed(OpalRequestBody *body, const char *data, size_t length, size_t *used,
                          unsigned char *out, size_t capacity, size_t *made) {
    *used = *made = 0;
    if (body->limit > OPAL_REQUEST_BODY_LIMIT || body->total > body->limit ||
        body->remaining > body->limit - body->total) return 413;
    if (body->phase == OPAL_CHUNK_DONE || (!body->chunked && !body->remaining)) return 1;
    while (*used < length) {
        if (body->chunked && body->phase != OPAL_CHUNK_DATA) {
            int status = opal_chunk_frame(body, (unsigned char)data[(*used)++]);
            if (status) return status;
            continue;
        }
        if (*made == capacity) break;
        size_t n = length - *used;
        if (n > capacity - *made) n = capacity - *made;
        if (n > body->remaining) n = body->remaining;
        memcpy(out + *made, data + *used, n);
        *used += n;
        *made += n;
        body->total += n;
        body->remaining -= n;
        if (!body->remaining) {
            if (!body->chunked) return 1;
            body->phase = OPAL_CHUNK_CR;
        }
    }
    return 0;
}
#endif
