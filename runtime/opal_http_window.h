/* Curl owns callback storage. Only one bounded raw copy can cross to the
 * scheduler; acknowledgement is the NEXT pull, not receipt of this chunk. */
#ifndef OPAL_HTTP_WINDOW_H
#define OPAL_HTTP_WINDOW_H
#define OPAL_DOWNLOAD_WINDOW 16384

typedef struct OpalHttpWindow {
    OpalHttpLane *lane;
    unsigned char bytes[OPAL_DOWNLOAD_WINDOW];
    size_t length;
    int headers_ready, demand;
    int32_t status;
    size_t header_bytes;
    int64_t published;
} OpalHttpWindow;

/* Call only with the lane locked. An event cannot be replaced until the
 * scheduler requests more data or starts retirement. */
static void opal_download_stamp(OpalHttpWindow *window) {
    if (opal_monotonic_time_ms(&window->published)) window->published = -1;
}

#ifdef OPAL_HAS_CURL
/* Called with the lane locked. Only the raw worker sleeps; the scheduler
 * always returns to its queue after sampling the handoff state. */
static int opal_download_wait(OpalHttpPacket *packet) {
    OpalHttpWindow *window = packet->stream;
    OpalWorker *worker = &window->lane->worker;
    opal_worker_signal(worker);
    while (!packet->stopped && !window->demand) opal_worker_wait(worker, -1);
    return !packet->stopped;
}

/* The header callback receives complete lines. Charge interim blocks and
 * trailers too, but never append trailers to already published metadata. */
static size_t opal_download_header(OpalHttpPacket *packet, char *bytes, size_t size, size_t count) {
    OpalHttpWindow *window = packet->stream;
    if (!size || count > (OPAL_HTTP_HEADERS - window->header_bytes) / size) {
        packet->error = "HttpResponseSizeError";
        return 0;
    }
    size_t length = size * count;
    window->header_bytes += length;
    if (window->headers_ready) return length;
    if (!packet->header_length) {
        char *space = memchr(bytes, ' ', length);
        if (!space || length < 5 || memcmp(bytes, "HTTP/", 5) ||
            length - (size_t)(space - bytes) < 5 || space[1] < '1' || space[1] > '5' ||
            space[2] < '0' || space[2] > '9' || space[3] < '0' || space[3] > '9' ||
            (space[4] != ' ' && space[4] != '\r' && space[4] != '\n')) {
            packet->error = "HttpProtocolError";
            return 0;
        }
        window->status = (space[1] - '0') * 100 + (space[2] - '0') * 10 + space[3] - '0';
    }
    if (!opal_http_append(packet, &packet->headers, &packet->header_length,
                          OPAL_HTTP_HEADERS, bytes, size, count)) return 0;
    if (!(length == 2 && !memcmp(bytes, "\r\n", 2)) && !(length == 1 && *bytes == '\n')) return length;
    if (window->status < 200) {
        if (window->status == 101) {
            packet->error = "HttpProtocolError";
            return 0;
        }
        packet->header_length = 0;
        return length;
    }
    OpalWorker *worker = &window->lane->worker;
    opal_worker_lock(worker);
    opal_download_stamp(window);
    window->headers_ready = 1;
    int proceed = opal_download_wait(packet);
    opal_worker_unlock(worker);
    return proceed ? length : 0;
}

static size_t opal_download_body(OpalHttpPacket *packet, char *bytes, size_t size, size_t count) {
    OpalHttpWindow *window = packet->stream;
    if (!window->headers_ready || !size || count > SIZE_MAX / size) {
        packet->error = "HttpProtocolError";
        return 0;
    }
    size_t length = count * size, offset = 0;
    OpalWorker *worker = &window->lane->worker;
    opal_worker_lock(worker);
    while (offset < length && !packet->stopped) {
        if (!window->demand || window->length) abort();
        size_t part = length - offset;
        if (part > sizeof(window->bytes)) part = sizeof(window->bytes);
        memcpy(window->bytes, bytes + offset, part);
        opal_download_stamp(window);
        window->length = part;
        window->demand = 0;
        offset += part;
        if (!opal_download_wait(packet)) break;
    }
    int stopped = packet->stopped;
    opal_worker_unlock(worker);
    return stopped ? 0 : length;
}
#endif
#endif
