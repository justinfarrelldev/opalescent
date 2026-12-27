/* Fake only the curl callback source. Handshakes use the real mailbox and
 * require zero prefetch before the first pull and between consecutive pulls. */
static OPAL_WORKER_ENTRY download_producer(void *data) {
    OpalHttpLane *lane = data;
    OpalHttpPacket *packet = lane->packet;
    char interim[] = "HTTP/1.1 103 Early Hints\r\n";
    char final[] = "HTTP/1.1 404 Not Found\r\n";
    char blank[] = "\r\n";
    assert(opal_http_header(interim, 1, strlen(interim), packet) == strlen(interim));
    assert(opal_http_header(blank, 1, 2, packet) == 2);
    assert(opal_http_header(final, 1, strlen(final), packet) == strlen(final));
    if (!opal_http_header(blank, 1, 2, packet)) {
        opal_worker_lock(&lane->worker);
        assert(packet->stopped && !packet->error);
        packet->done = 1;
        opal_worker_signal(&lane->worker);
        opal_worker_unlock(&lane->worker);
        return 0;
    }
    char bytes[OPAL_DOWNLOAD_WINDOW + 3];
    memset(bytes, 0xff, sizeof(bytes));
    bytes[1] = 0;
    memcpy(bytes + OPAL_DOWNLOAD_WINDOW, "end", 3);
    size_t sent = opal_http_body(bytes, 1, sizeof(bytes), packet);
    if (sent) {
        char trailer[] = "Late: metadata\r\n";
        assert(opal_http_header(trailer, 1, strlen(trailer), packet) == strlen(trailer));
    }
    opal_worker_lock(&lane->worker);
    assert(sent == (packet->stopped ? 0 : sizeof(bytes)));
    packet->done = 1;
    opal_worker_signal(&lane->worker);
    opal_worker_unlock(&lane->worker);
    return 0;
}

static void download_window(int abandon) {
    OpalHttpPacket packet = {0};
    OpalHttpLane lane = {.packet = &packet};
    OpalHttpWindow window = {.lane = &lane};
    packet.stream = &window;
    OpalWorker *worker = &lane.worker;
    opal_worker_start(worker, download_producer, &lane);
    opal_worker_lock(worker);
    while (!window.headers_ready) opal_worker_wait(worker, -1);
    assert(window.status == 404 && !window.length && !packet.body && !packet.done);
    assert(packet.header_length == strlen("HTTP/1.1 404 Not Found\r\n\r\n"));
    if (abandon != 2) {
        window.demand = 1;
        opal_worker_signal(worker);
        while (!window.length) opal_worker_wait(worker, -1);
        assert(window.length == OPAL_DOWNLOAD_WINDOW && !window.demand && !packet.done);
        assert(window.bytes[0] == 0xff && window.bytes[1] == 0);
        window.length = 0;
    }
    if (!abandon) {
        window.demand = 1;
        opal_worker_signal(worker);
        while (!window.length) opal_worker_wait(worker, -1);
        assert(window.length == 3 && !memcmp(window.bytes, "end", 3) && !packet.done);
        window.length = 0;
        window.demand = 1;
    } else packet.stopped = 1;
    opal_worker_signal(worker);
    while (!packet.done) opal_worker_wait(worker, -1);
    opal_worker_unlock(worker);
    opal_worker_join(worker);
    assert(!packet.error && !packet.body && !window.length);
    assert(packet.header_length == strlen("HTTP/1.1 404 Not Found\r\n\r\n"));
    free(packet.headers);
}

static OPAL_WORKER_ENTRY download_body_after_stop(void *data) {
    OpalHttpLane *lane = data;
    OpalHttpPacket *packet = lane->packet;
    OpalWorker *worker = &lane->worker;
    opal_worker_lock(worker);
    while (!packet->stopped) opal_worker_wait(worker, -1);
    opal_worker_unlock(worker);
    assert(!opal_download_body(packet, "x", 1));
    assert(packet->cancel_seen && !packet->error && !packet->stream->length);
    return 0;
}

static void download_stop_before_body(void) {
    OpalHttpPacket packet = {0};
    OpalHttpLane lane = {.packet = &packet};
    OpalHttpWindow window = {.lane = &lane, .demand = 1};
    packet.stream = &window;
    OpalWorker *worker = &lane.worker;
    opal_worker_start(worker, download_body_after_stop, &lane);
    opal_worker_lock(worker);
    packet.stopped = 1;
    opal_worker_signal(worker);
    opal_worker_unlock(worker);
    opal_worker_join(worker);
}
