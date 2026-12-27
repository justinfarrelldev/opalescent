/* Standalone service fixture only. This runs in the raw storage worker:
 * no access to the executor, generated frame or reference-counted values. */
#include <stdatomic.h>
static atomic_int parked;
int __real_rename(const char *, const char *);
int __wrap_rename(const char *source, const char *destination) {
    const char *gate = getenv("OPAL_SAVE_BARRIER");
    if (gate) {
        int fd = atoi(gate);
        char release = 0;
        atomic_store(&parked, 1);
        if (fd <= 2 || write(fd, "R", 1) != 1 || read(fd, &release, 1) != 1 || release != 'G') abort();
        atomic_store(&parked, 0);
    }
    return __real_rename(source, destination);
}

/* Scheduler-thread probes. The ordinary send closes its private producer
 * after the admission decision. Only observe the queue while the storage
 * barrier prevents the database task from taking another packet. */
static int observed, fail_accept;
void __real_opal_std_channel_finish(OpalChannelOwner *);
void __wrap_opal_std_channel_finish(OpalChannelOwner *owner) {
    const char *scenario = getenv("OPAL_DRAIN_CASE");
    if (scenario && atomic_load(&parked) && owner->endpoint && !owner->endpoint->channel->reply) {
        OpalChannel *queue = owner->endpoint->channel;
        int draining = !strcmp(scenario, "drain");
        if (draining && queue->count) abort();
        if (!observed && (draining ? queue->sealed : queue->count == 1)) {
            observed = 1;
            fail_accept = !strcmp(scenario, "fail_listener");
            if (write(atoi(getenv("OPAL_SAVE_BARRIER")), draining ? "E" : "Q", 1) != 1) abort();
        }
    }
    __real_opal_std_channel_finish(owner);
}

static int accepted_or_failed(int peer) {
    if (peer < 0 || !fail_accept) return peer;
    fail_accept = 0;
    close(peer);
    if (write(atoi(getenv("OPAL_SAVE_BARRIER")), "F", 1) != 1) abort();
    errno = EMFILE;
    return -1;
}

#if defined(__linux__)
int __real_accept4(int, struct sockaddr *, socklen_t *, int);
int __wrap_accept4(int fd, struct sockaddr *address, socklen_t *length, int flags) {
    return accepted_or_failed(__real_accept4(fd, address, length, flags));
}
#endif
int __real_accept(int, struct sockaddr *, socklen_t *);
int __wrap_accept(int fd, struct sockaddr *address, socklen_t *length) {
    return accepted_or_failed(__real_accept(fd, address, length));
}
