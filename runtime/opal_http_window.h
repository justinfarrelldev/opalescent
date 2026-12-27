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
    if (packet->stopped) packet->cancel_seen = 1;
    return !packet->stopped;
}

static int opal_download_publish_headers(OpalHttpPacket *packet) {
    OpalHttpWindow *window = packet->stream;
    OpalWorker *worker = &window->lane->worker;
    opal_worker_lock(worker);
    opal_download_stamp(window);
    window->status = (int32_t)packet->status;
    window->headers_ready = 1;
    int proceed = opal_download_wait(packet);
    opal_worker_unlock(worker);
    return proceed;
}

static size_t opal_download_body(OpalHttpPacket *packet, const char *bytes, size_t length) {
    OpalHttpWindow *window = packet->stream;
    size_t offset = 0;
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
    if (stopped) packet->cancel_seen = 1;
    opal_worker_unlock(worker);
    return stopped ? 0 : length;
}
#endif
#endif
