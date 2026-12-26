/* Standalone audited database executable only. Observe the accept syscall
 * and first handler read independently. No test hooks in the runtime. */
#include <assert.h>
#ifdef NDEBUG
#error "Database transport evidence requires active assertions"
#endif

ssize_t __real_send(int, const void *, size_t, int);
ssize_t __real_recv(int, void *, size_t, int);
int __real_close(int);
int __real_connect(int, const struct sockaddr *, socklen_t);

static const char insert[] = "1\nINSERT INTO users VALUES (46, 'Committed');";
static int cut_fd = -1, quit_fd = -1;
static unsigned requests, connects, prefix, interrupted, received, split, released;
static unsigned admitted, accepted;
static int active[9], descriptors[9];
static unsigned live;

static int mode(const char *name) {
    const char *value = getenv("OPAL_DATABASE_AUDIT");
    return value && !strcmp(value, name);
}

int __wrap_connect(int fd, const struct sockaddr *address, socklen_t size) {
    if (mode("client")) {
        ++connects;
        assert(connects == 1);
    }
    return __real_connect(fd, address, size);
}

/* Even an unsuccessful speculative accept is a violation at capacity. */
static void before_accept(void) {
    if (!mode("saturation")) return;
    assert(live < 8);
    if (accepted == 8) assert(released);
}

static int after_accept(int fd) {
    if (fd >= 0 && mode("saturation")) {
        assert(accepted < 9);
        descriptors[accepted++] = fd;
        ++live;
    }
    return fd;
}

#if defined(__linux__)
int __real_accept4(int, struct sockaddr *, socklen_t *, int);
int __wrap_accept4(int fd, struct sockaddr *address, socklen_t *length, int flags) {
    before_accept();
    return after_accept(__real_accept4(fd, address, length, flags));
}
#endif
int __real_accept(int, struct sockaddr *, socklen_t *);
int __wrap_accept(int fd, struct sockaddr *address, socklen_t *length) {
    before_accept();
    return after_accept(__real_accept(fd, address, length));
}

int __wrap_close(int fd) {
    if (mode("saturation") && fd >= 0) {
        for (unsigned i = 0; i < accepted; ++i) {
            if (descriptors[i] != fd) continue;
            assert(live && (released || (fd == quit_fd && accepted == 8)));
            descriptors[i] = -1;
            --live;
        }
        for (unsigned i = 0; i < admitted; ++i) {
            if (active[i] != fd) continue;
            if (!released) {
                assert(fd == quit_fd && admitted == 8);
                released = 1;
            }
            active[i] = -1;
        }
    }
    return __real_close(fd);
}

static void observe_reader(int fd, OpalTcpHandle *peer) {
    for (unsigned i = 0; i < admitted; ++i)
        if (active[i] == fd) return;
    assert(admitted < 9 && peer->listener && peer->listener->clients <= 8);
    if (admitted == 8) assert(released && peer->listener->clients == 8);
    active[admitted++] = fd;
}

static int matches(const OpalBytes *body, const char *text) {
    return body->length == strlen(text) && !memcmp(body->data, text, body->length);
}

ssize_t __wrap_recv(int fd, void *data, size_t size, int flags) {
    if (mode("client")) {
        ssize_t n = __real_recv(fd, data, size, flags);
        if (n > 0) received += (unsigned)n;
        return n;
    }
    if (!mode("saturation") && !mode("mutations")) return __real_recv(fd, data, size, flags);
    OpalTcpOperation *op = opal_async_frame(opal_current_task);
    assert(op->framed && op->kind == OPAL_TCP_READ);
    if (mode("saturation")) observe_reader(fd, op->handle);
    /* A kernel read can never coalesce the two UTF-8 octets here. */
    ssize_t n = __real_recv(fd, data, 1, flags);
    if (n != 1 || !op->bytes) return n;
    if (op->written && op->bytes->data[op->written - 1] == 0xc3 && *(unsigned char *)data == 0xab)
        ++split;
    if (size == 1 && matches(op->bytes, insert)) {
        ++requests;
        assert(requests == 1);
        cut_fd = fd;
    }
    if (size == 1 && matches(op->bytes, "22\nQUIT;")) {
        assert(admitted == 8 && !released);
        quit_fd = fd;
    }
    return n;
}

ssize_t __wrap_send(int fd, const void *data, size_t size, int flags) {
    if (mode("client")) {
        OpalTcpOperation *op = opal_async_frame(opal_current_task);
        if (!op->prefix_used) {
            assert(matches(op->bytes, insert));
            ++requests;
        }
    }
    if (fd != cut_fd) return __real_send(fd, data, size, flags);
    OpalTcpOperation *op = opal_async_frame(opal_current_task);
    assert(matches(op->bytes, "1\n200\n1 row inserted."));
    if (prefix < 2) {
        ssize_t n = __real_send(fd, data, 2 - prefix, flags);
        if (n > 0) prefix += (unsigned)n;
        return n;
    }
    assert(op->prefix_used == 2 && !op->written);
    cut_fd = -1;
    ++interrupted;
    errno = EPIPE;
    return -1;
}

__attribute__((destructor)) static void verify_database(void) {
    const char *name = getenv("OPAL_DATABASE_AUDIT");
    if (!name) return;
    if (mode("client")) assert(connects == 1 && requests == 1 && received == 2);
    else if (mode("mutations")) assert(split && requests == 1 && interrupted == 1 && prefix == 2);
    else if (mode("saturation")) {
        assert(accepted == 9 && admitted == 9 && released && !live);
        for (unsigned i = 0; i < admitted; ++i) assert(active[i] == -1);
    } else assert(mode("restart"));
    fprintf(stderr, "database %s verified\n", name);
}
