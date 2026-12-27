/* Same-directory publication. Keep the exclusive temporary open from
 * creation through the last byte. Cancellation may withdraw before the
 * commit decision; after that decision we must join, never undo or replay. */
static const char *opal_replace_error(int code) {
    switch (code) {
        case EACCES: case EPERM: return "PermissionDeniedError";
        case EISDIR: return "IsADirectoryError";
        case EINVAL: case ENAMETOOLONG: case ENOTDIR: return "InvalidPathError";
        case ENOSPC: return "FilesystemFullError";
        default: return "WriteFailureError";
    }
}

/* The OS may refuse to remove an exclusive temporary. A stopped write
 * still owes that error to its owner; never replace an earlier failure. */
static void opal_replace_remove(OpalFilePacket *packet, const char *path) {
    if (opal_unlink(path) && errno != ENOENT) packet->unlink_error = opal_replace_error(errno);
}

static FILE *opal_replace_create(char *temporary, OpalFilePacket *packet) {
    const char *path = packet->path;
    /* Never extend a valid NAME_MAX component. Keep the directory (including
     * a drive-relative Windows prefix) and choose a distinct initial byte so
     * even an absent destination cannot be created as its own temporary. */
    const char *base = path;
#if OPAL_WINDOWS
    if (path[0] && path[1] == ':') base += 2;
#endif
    for (const char *p = base; *p; ++p)
        if (*p == '/' || (OPAL_WINDOWS && *p == '\\')) base = p + 1;
    size_t prefix = (size_t)(base - path);
    memcpy(temporary, path, prefix);
    char initial = *base == '.' ? '_' : '.';
#if OPAL_WINDOWS
    for (unsigned attempt = 0; attempt < 256; ++attempt) {
        snprintf(temporary + prefix, 40, "%copa.%lu.%lu.%u", initial,
                 (unsigned long)GetCurrentProcessId(), (unsigned long)GetCurrentThreadId(), attempt);
        FILE *file = opal_fopen(temporary, "wbx");
        if (file || errno != EEXIST) return file;
    }
    return NULL;
#else
    snprintf(temporary + prefix, 40, "%copa.XXXXXX", initial);
    int fd = mkstemp(temporary);
    if (fd < 0) return NULL;
    FILE *file = fcntl(fd, F_SETFD, FD_CLOEXEC) < 0 ? NULL : fdopen(fd, "wb");
    if (!file) {
        int failure = errno;
        if (close(fd)) packet->close_error = opal_replace_error(errno);
        opal_replace_remove(packet, temporary);
        errno = failure;
    }
    return file;
#endif
}

static int opal_replace_stopped(OpalFilePacket *packet) {
    opal_worker_lock(&packet->worker);
    int stop = packet->stop;
    opal_worker_unlock(&packet->worker);
    return stop;
}

static const char *opal_replace_raw(OpalFilePacket *packet) {
    struct opal_stat_result info;
    if (!opal_stat(packet->path, &info) && info.is_directory) return "IsADirectoryError";
    char temporary[OPAL_FILE_PATH + 40];
    FILE *file = opal_replace_create(temporary, packet);
    if (!file) return opal_replace_error(errno);
    const char *failure = NULL;
    size_t offset = 0;
    while (offset < packet->length && !opal_replace_stopped(packet)) {
        size_t n = packet->length - offset;
        if (n > OPAL_FILE_CHUNK) n = OPAL_FILE_CHUNK;
        if (fwrite(packet->data + offset, 1, n, file) != n) {
            failure = opal_replace_error(errno);
            break;
        }
        offset += n;
    }
    if (fclose(file)) {
        if (failure) packet->close_error = opal_replace_error(errno);
        else failure = opal_replace_error(errno);
    }
    if (!failure && !opal_replace_stopped(packet)) {
        if (!opal_replace_path(temporary, packet->path)) return NULL;
        failure = opal_replace_error(errno);
    }
    opal_replace_remove(packet, temporary);
    return failure;
}

/* The cold task owns a share, not a copy on another thread. Transfer one
 * bounded prefix per turn into private raw storage before starting I/O. */
static int opal_replace_copy(OpalFileRequest *request) {
    OpalFilePacket *packet = request->packet;
    const unsigned char *source = packet->text ? request->input : ((OpalBytes *)request->input)->data;
    if (!packet->data) {
        if (packet->text) {
            size_t n = strnlen((const char *)source + packet->length, OPAL_FILE_CHUNK);
            if (n > OPAL_FILE_LIMIT - packet->length) return -1;
            packet->length += n;
            if (n == OPAL_FILE_CHUNK) return 0;
        } else {
            packet->length = ((OpalBytes *)request->input)->length;
            if (packet->length > OPAL_FILE_LIMIT) return -1;
        }
        if (!packet->length) return 1;
        packet->data = malloc(packet->length);
        if (!packet->data) return -1;
    }
    size_t count = packet->length - request->copied;
    if (count > OPAL_FILE_CHUNK) count = OPAL_FILE_CHUNK;
    memcpy(packet->data + request->copied, source + request->copied, count);
    request->copied += count;
    return request->copied == packet->length;
}
