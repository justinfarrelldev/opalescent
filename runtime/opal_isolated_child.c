#define _GNU_SOURCE 1
#include "opal_isolated.h"
#include "opal_isolated_posix.h"
#include "opal_isolated_wire.h"
#include <stdlib.h>
#include <string.h>

bool opal_isolated_child_requested(int argc, char *const argv[]) {
    return argc == 2 && !strcmp(argv[1], OPAL_ISOLATED_CHILD_ARGUMENT);
}

#if OPAL_ISOLATED_POSIX
#include <poll.h>

typedef enum { CHILD_PACKET_OK, CHILD_PACKET_CLOSED, CHILD_PACKET_ERROR } OpalIsolatedChildRead;
struct OpalIsolatedChild { uint32_t output_limit; bool replied, failed; };

static bool opal_isolated_child_endpoint(int fd, int type) {
    struct ucred peer;
    int actual;
    socklen_t size = sizeof(actual);
    if (getsockopt(fd, SOL_SOCKET, SO_TYPE, &actual, &size) || actual != type) return false;
    size = sizeof(peer);
    return !getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &peer, &size) && size == sizeof(peer) &&
           peer.pid == getppid() && peer.uid == geteuid() && !fcntl(fd, F_SETFD, FD_CLOEXEC);
}

static bool opal_isolated_child_wait(short events) {
    struct pollfd fd = {OPAL_ISOLATED_CHILD_DATA, events, 0};
    for (;;) {
        if (poll(&fd, 1, -1) > 0) return true;
        if (errno != EINTR) return false;
    }
}

static OpalIsolatedChildRead opal_isolated_child_read(uint8_t *bytes, size_t size) {
    while (size) {
        ssize_t n = recv(OPAL_ISOLATED_CHILD_DATA, bytes, size, MSG_DONTWAIT);
        if (n > 0) {
            bytes += n;
            size -= (size_t)n;
        } else if (n == 0) {
            return CHILD_PACKET_CLOSED;
        } else if (errno != EINTR && (errno != EAGAIN || !opal_isolated_child_wait(POLLIN))) {
            return CHILD_PACKET_ERROR;
        }
    }
    return CHILD_PACKET_OK;
}

static bool opal_isolated_child_write(const uint8_t *bytes, size_t size) {
    while (size) {
        ssize_t n = opal_isolated_write_ipc(OPAL_ISOLATED_CHILD_DATA, bytes, size);
        if (n > 0) {
            bytes += n;
            size -= (size_t)n;
        } else if (n == 0 || (errno != EINTR && (errno != EAGAIN || !opal_isolated_child_wait(POLLOUT)))) {
            return false;
        }
    }
    return true;
}

bool opal_isolated_child_stopping(const OpalIsolatedChild *child) {
    (void)child;
    /* The parent never writes another payload after the request. Its
     * half-close is the stop signal, leaving replies and diagnostics intact. */
    uint8_t unexpected;
    ssize_t n = recv(OPAL_ISOLATED_CHILD_DATA, &unexpected, 1, MSG_PEEK | MSG_DONTWAIT);
    return n >= 0 || (errno != EAGAIN && errno != EINTR);
}

static bool opal_isolated_child_send(OpalIsolatedChild *child, uint32_t tag, const uint8_t *bytes, size_t size) {
    if (child->replied) abort();
    child->replied = true;
    uint8_t header[OPAL_ISOLATED_HEADER_SIZE];
    opal_isolated_header(header, tag, (uint32_t)size, 0);
    child->failed = !opal_isolated_child_write(header, sizeof(header)) || !opal_isolated_child_write(bytes, size);
    return !child->failed;
}

bool opal_isolated_child_transfer_failure(OpalIsolatedChild *child) {
    return opal_isolated_child_send(child, OPAL_ISOLATED_WIRE_TRANSFER_FAILURE, NULL, 0);
}

bool opal_isolated_child_reply(OpalIsolatedChild *child, OpalIsolatedPacketKind kind,
                               const uint8_t *bytes, size_t size) {
    if ((kind != OPAL_ISOLATED_SUCCESS && kind != OPAL_ISOLATED_APPLICATION_ERROR && kind != OPAL_ISOLATED_STOPPED) ||
        size > child->output_limit || (size && !bytes)) {
        opal_isolated_child_transfer_failure(child);
        return false;
    }
    return opal_isolated_child_send(child, (uint32_t)kind, bytes, size);
}

bool opal_isolated_child_diagnostic(const OpalIsolatedChild *child, const uint8_t *bytes, size_t size) {
    (void)child;
    if (!size) return true;
    if (!bytes || size > OPAL_ISOLATED_DIAGNOSTIC_LIMIT) return false;
    return opal_isolated_write_ipc(OPAL_ISOLATED_CHILD_DIAGNOSTICS, bytes, size) == (ssize_t)size;
}

static int opal_isolated_child_dispatch(OpalIsolatedDispatch dispatch) {
    uint8_t header[OPAL_ISOLATED_HEADER_SIZE];
    OpalIsolatedChildRead read = opal_isolated_child_read(header, sizeof(header));
    OpalIsolatedChild child = {0};
    if (read == CHILD_PACKET_CLOSED) return !opal_isolated_child_send(&child, OPAL_ISOLATED_STOPPED, NULL, 0);
    if (read == CHILD_PACKET_ERROR) return 1;
    uint32_t entry = opal_isolated_read_word(header + 4), size = opal_isolated_read_word(header + 8);
    child.output_limit = opal_isolated_read_word(header + 12);
    if (opal_isolated_read_word(header) != OPAL_ISOLATED_MAGIC || !entry ||
        size > OPAL_ISOLATED_PACKET_LIMIT || child.output_limit > OPAL_ISOLATED_PACKET_LIMIT)
        return !opal_isolated_child_transfer_failure(&child);

    uint8_t *input = size ? malloc(size) : NULL;
    if (size && !input) abort();
    read = opal_isolated_child_read(input, size);
    if (read == CHILD_PACKET_OK && !opal_isolated_child_stopping(&child)) dispatch(&child, entry, input, size);
    free(input);
    if (!child.replied && (read == CHILD_PACKET_CLOSED || opal_isolated_child_stopping(&child)))
        opal_isolated_child_send(&child, OPAL_ISOLATED_STOPPED, NULL, 0);
    return child.failed || !child.replied || read == CHILD_PACKET_ERROR;
}

int opal_isolated_child_main(OpalIsolatedDispatch dispatch) {
    if (!dispatch || !opal_isolated_child_endpoint(OPAL_ISOLATED_CHILD_DATA, SOCK_STREAM) ||
        !opal_isolated_child_endpoint(OPAL_ISOLATED_CHILD_DIAGNOSTICS, SOCK_SEQPACKET)) return 1;
    int result = opal_isolated_child_dispatch(dispatch);
    /* End the reply stream even if a concurrent spawn still holds a copy
     * of this endpoint before its close-from actions run. */
    shutdown(OPAL_ISOLATED_CHILD_DATA, SHUT_WR);
    close(OPAL_ISOLATED_CHILD_DATA);
    close(OPAL_ISOLATED_CHILD_DIAGNOSTICS);
    return result;
}
#else
int opal_isolated_child_main(OpalIsolatedDispatch dispatch) { (void)dispatch; return 1; }
bool opal_isolated_child_stopping(const OpalIsolatedChild *child) { (void)child; return true; }
bool opal_isolated_child_transfer_failure(OpalIsolatedChild *child) { (void)child; return false; }
bool opal_isolated_child_reply(OpalIsolatedChild *child, OpalIsolatedPacketKind kind,
                               const uint8_t *bytes, size_t size) {
    (void)kind;
    (void)bytes;
    (void)size;
    return opal_isolated_child_transfer_failure(child);
}
bool opal_isolated_child_diagnostic(const OpalIsolatedChild *child, const uint8_t *bytes, size_t size) {
    (void)child;
    (void)bytes;
    (void)size;
    return false;
}
#endif
