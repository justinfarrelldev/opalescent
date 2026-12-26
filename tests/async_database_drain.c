/* Standalone service fixture only. This runs in the raw storage worker:
 * no access to the executor, generated frame or reference-counted values. */
int __real_rename(const char *, const char *);
int __wrap_rename(const char *source, const char *destination) {
    const char *gate = getenv("OPAL_SAVE_BARRIER");
    if (gate) {
        int fd = atoi(gate);
        char release = 0;
        if (fd <= 2 || write(fd, "R", 1) != 1 || read(fd, &release, 1) != 1 || release != 'G') abort();
    }
    return __real_rename(source, destination);
}

/* Scheduler-thread probes. The ordinary send closes its private producer
 * after the admission decision. A buffered packet proves the second SAVE
 * made it past the queue boundary, independent of client write timing. */
static int queued_save;
void __real_opal_std_channel_finish(OpalChannelOwner *);
void __wrap_opal_std_channel_finish(OpalChannelOwner *owner) {
    const char *scenario = getenv("OPAL_DRAIN_CASE");
    if (scenario && !strcmp(scenario, "fail_listener") && !queued_save && owner->endpoint &&
        !owner->endpoint->channel->reply && owner->endpoint->channel->count) {
        queued_save = 1;
        if (write(atoi(getenv("OPAL_SAVE_BARRIER")), "Q", 1) != 1) abort();
    }
    __real_opal_std_channel_finish(owner);
}

static int accepted_or_failed(int peer) {
    if (peer < 0 || queued_save != 1) return peer;
    queued_save = 2;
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
