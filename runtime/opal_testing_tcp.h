/* Compiled only into the per-attempt native worker. The script stores raw
 * octets, never a pointer into generated code or a borrowed World. */
#ifndef OPAL_TESTING_TCP_H
#define OPAL_TESTING_TCP_H
#if defined(OPAL_VIRTUAL_TEST_REPLAY) && !OPAL_WINDOWS

enum { OPAL_SCRIPT_PEERS = 16, OPAL_SCRIPT_FRAME = 65536 };
typedef struct {
    char address[OPAL_TCP_ADDRESS];
    int attempts, active;
    size_t expected, sent;
    unsigned char frame[4 + OPAL_SCRIPT_FRAME];
    size_t length, offset, window;
    int stall;
    unsigned char captured[2 * (4 + OPAL_SCRIPT_FRAME)];
} OpalScriptPeer;

static OpalScriptPeer opal_script_peers[OPAL_SCRIPT_PEERS];
static size_t opal_script_count;
static const char *opal_script_failure;

static OpalScriptPeer *opal_script_find(const char *address) {
    for (size_t i = 0; i < opal_script_count; ++i)
        if (!strncmp(address, opal_script_peers[i].address, OPAL_TCP_ADDRESS)) return &opal_script_peers[i];
    return NULL;
}

void script_connect(const char *address, const OpalBytes *expected) {
    size_t n = strnlen(address, OPAL_TCP_ADDRESS);
    if (!n || n == OPAL_TCP_ADDRESS || opal_script_count == OPAL_SCRIPT_PEERS ||
        !expected->length || expected->length > OPAL_SCRIPT_FRAME || opal_script_find(address)) {
        opal_script_failure = "invalid or duplicate TCP connection script";
        return;
    }
    OpalScriptPeer *peer = &opal_script_peers[opal_script_count++];
    memcpy(peer->address, address, n + 1);
    uint32_t size = htonl((uint32_t)expected->length);
    memcpy(peer->frame, &size, sizeof(size));
    memcpy(peer->frame + sizeof(size), expected->data, expected->length);
    peer->expected = expected->length + sizeof(size);
}

/* Replay exact wire bytes through the normal prefix and size checks.
 * A nonzero window distinguishes an incoming peer from a client script. */
void scripted_peer(const char *address, const OpalBytes *input, int64_t window, _Bool stall) {
    size_t n = strnlen(address, OPAL_TCP_ADDRESS);
    if (!n || n == OPAL_TCP_ADDRESS || opal_script_count == OPAL_SCRIPT_PEERS ||
        window <= 0 || window > OPAL_SCRIPT_FRAME || input->length > OPAL_SCRIPT_FRAME + 4 ||
        opal_script_find(address)) {
        opal_script_failure = "invalid or duplicate scripted TCP peer";
        return;
    }
    OpalScriptPeer *peer = &opal_script_peers[opal_script_count++];
    memcpy(peer->address, address, n + 1);
    if (input->length) memcpy(peer->frame, input->data, input->length);
    peer->length = input->length;
    peer->window = (size_t)window;
    peer->stall = stall;
}

OpalAsyncVoidResult captured_frames(const char *address) {
    OpalScriptPeer *peer = opal_script_find(address);
    if (!peer || !peer->window) {
        opal_script_failure = "unknown scripted TCP peer";
        return (OpalAsyncVoidResult){.error = "AllocationFailureError"};
    }
    OpalBytes *bytes = opal_bytes_try_storage(peer->sent, 1);
    if (!bytes) return (OpalAsyncVoidResult){.error = "AllocationFailureError"};
    if (peer->sent) memcpy(bytes->data, peer->captured, peer->sent);
    return (OpalAsyncVoidResult){.value = bytes};
}

int64_t connection_attempts(const char *address) {
    OpalScriptPeer *peer = opal_script_find(address);
    return peer ? peer->attempts : 0;
}

int64_t pending_connections(void) {
    int64_t total = 0;
    for (size_t i = 0; i < opal_script_count; ++i) total += opal_script_peers[i].active;
    return total;
}

int opal_testing_tcp_has_script(void) {
    return opal_script_count != 0 || opal_script_failure != NULL;
}

/* Run after lifecycle cleanup, even if user code caught a transport error. */
const char *opal_testing_tcp_verify(void) {
    if (opal_script_failure) return opal_script_failure;
    for (size_t i = 0; i < opal_script_count; ++i) {
        OpalScriptPeer *peer = &opal_script_peers[i];
        if (peer->active) return "scripted TCP connection still open";
        if (peer->attempts != 1 || (!peer->window && peer->expected != peer->sent)) return "unmet scripted TCP request";
    }
    return NULL;
}

static ssize_t opal_script_send(OpalScriptPeer *peer, const void *source, size_t count) {
    if (peer->window) {
        if (count > sizeof(peer->captured) - peer->sent) {
            opal_script_failure = "scripted TCP capture is full";
            errno = EIO;
            return -1;
        }
        memcpy(peer->captured + peer->sent, source, count);
    } else if (count > peer->expected - peer->sent || memcmp(peer->frame + peer->sent, source, count)) {
        opal_script_failure = "unexpected scripted TCP request bytes";
        errno = EIO;
        return -1;
    }
    peer->sent += count;
    return (ssize_t)count;
}
#endif
#endif
