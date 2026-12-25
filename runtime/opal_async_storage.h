/* Filesystem jobs own raw packets, not generated frames or Perceus values.
 * A slot remains reserved through join and conversion, so completed reads
 * cannot accumulate an unbounded backlog of unconsumed native buffers. */
enum { OPAL_FILE_LANES = 4, OPAL_FILE_PATH = 4096, OPAL_FILE_LIMIT = 16 * 1024 * 1024,
       OPAL_FILE_CHUNK = 65536 };
static OPAL_THREAD_LOCAL unsigned opal_file_active;

typedef struct {
    OpalWorker worker;
    char path[OPAL_FILE_PATH];
    int text, stop, done;
    unsigned char *data;
    size_t length;
    const char *error;
} OpalFilePacket;

typedef struct {
    OpalAsyncTimer poll;
    OpalFilePacket *packet;
    size_t copied;
    int joined;
} OpalFileRead;

static const char *opal_file_read_error(int code) {
    switch (code) {
        case ENOENT: return "FileNotFoundError";
        case EPERM: case EACCES: return "PermissionDeniedError";
        case ENOTDIR: case EINVAL: case ENAMETOOLONG: return "InvalidPathError";
        case EISDIR: return "IsADirectoryError";
        default: return "ReadFailureError";
    }
}

static const char *opal_file_fill(OpalFilePacket *packet, FILE *file) {
    size_t capacity = 0;
    for (;;) {
        opal_worker_lock(&packet->worker);
        int stop = packet->stop;
        opal_worker_unlock(&packet->worker);
        if (stop) return NULL;
        if (packet->length == capacity) {
            if (capacity == OPAL_FILE_LIMIT) {
                if (fgetc(file) != EOF || ferror(file)) return "ReadFailureError";
                break;
            }
            capacity = capacity ? capacity * 2 : OPAL_FILE_CHUNK;
            unsigned char *data = realloc(packet->data, capacity);
            if (!data) return "ReadFailureError";
            packet->data = data;
        }
        size_t n = capacity - packet->length;
        if (n > OPAL_FILE_CHUNK) n = OPAL_FILE_CHUNK;
        size_t count = fread(packet->data + packet->length, 1, n, file);
        packet->length += count;
        if (ferror(file)) return opal_file_read_error(errno);
        if (!count) break;
    }
    if (packet->text && (memchr(packet->data, 0, packet->length) ||
        !opal_validate_utf8(packet->data, packet->length, NULL))) return "InvalidUtf8Error";
    return NULL;
}

static const char *opal_file_read_raw(OpalFilePacket *packet) {
    struct opal_stat_result info;
    if (opal_stat(packet->path, &info)) return opal_file_read_error(errno);
    if (info.is_directory) return "IsADirectoryError";
    if (!info.is_regular || info.size > OPAL_FILE_LIMIT) return "ReadFailureError";
#if OPAL_WINDOWS
    FILE *file = opal_fopen(packet->path, "rb");
#else
    /* Recheck the opened descriptor; a path replaced with a FIFO must not
     * leave cancellation waiting for an unrelated writer to connect. */
    int fd = open(packet->path, O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOCTTY);
    if (fd < 0) return opal_file_read_error(errno);
    struct stat opened;
    if (fstat(fd, &opened) || !S_ISREG(opened.st_mode)) {
        close(fd);
        return "ReadFailureError";
    }
    FILE *file = fdopen(fd, "rb");
    if (!file) { close(fd); return "ReadFailureError"; }
#endif
    if (!file) return opal_file_read_error(errno);
    const char *failure = opal_file_fill(packet, file);
    if (fclose(file) && !failure) failure = "ReadFailureError";
    return failure;
}

static OPAL_WORKER_ENTRY opal_file_worker(void *data) {
    OpalFilePacket *packet = data;
    packet->error = opal_file_read_raw(packet);
    opal_worker_lock(&packet->worker);
    packet->done = 1;
    opal_worker_unlock(&packet->worker);
    return 0;
}

static void opal_file_drop(void *data) {
    OpalFileRead *read = data;
    if (read->packet) free(read->packet->data);
    free(read->packet);
    read->packet = NULL;
}

static int32_t opal_file_finish(OpalFileRead *read, const char *error, int stop) {
    if (read->joined) --opal_file_active;
    if (stop && read->poll.result.value) {
        if (read->packet->text) opal_string_release(read->poll.result.value);
        else opal_rc_dec(read->poll.result.value);
        read->poll.result.value = NULL;
    }
    opal_file_drop(read);
    if (stop) return OPAL_ASYNC_CANCELLED;
    read->poll.result.error = error;
    opal_async_publish(read, &read->poll.result);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_file_step(void *data) {
    OpalFileRead *read = data;
    OpalFilePacket *packet = read->packet;
    OpalAsyncTimer *timer = &read->poll;
    int stop = opal_async_cancel_requested();
    if (!timer->drain_on_stop) {
        if (!packet || stop) return opal_file_finish(read, "ReadFailureError", stop);
        if (!packet->path[0]) return opal_file_finish(read, "InvalidPathError", 0);
        if (opal_file_active >= OPAL_FILE_LANES ||
            !opal_worker_try_start(&packet->worker, opal_file_worker, packet))
            return opal_file_finish(read, "ReadFailureError", 0);
        ++opal_file_active;
        timer->drain_on_stop = 1;
    }
    if (!read->joined) {
        opal_worker_lock(&packet->worker);
        packet->stop = stop;
        int done = packet->done;
        opal_worker_unlock(&packet->worker);
        if (!done) {
            timer->armed = 0;
            timer->duration = 2;
            return OPAL_ASYNC_TIMER;
        }
        opal_worker_join(&packet->worker);
        read->joined = 1;
        if (packet->error || stop) return opal_file_finish(read, packet->error, stop);
        if (packet->text) timer->result.value = opal_std_string_alloc_private(packet->length + 1);
        else timer->result.value = opal_bytes_try_storage(packet->length, 1);
        if (!timer->result.value) return opal_file_finish(read, "ReadFailureError", 0);
    }
    if (stop) return opal_file_finish(read, NULL, 1);
    unsigned char *dest = packet->text ? timer->result.value : ((OpalBytes *)timer->result.value)->data;
    size_t n = packet->length - read->copied;
    if (n > OPAL_FILE_CHUNK) n = OPAL_FILE_CHUNK;
    if (n) memcpy(dest + read->copied, packet->data + read->copied, n);
    read->copied += n;
    if (read->copied < packet->length) return OPAL_ASYNC_YIELD;
    if (packet->text) dest[packet->length] = 0;
    return opal_file_finish(read, NULL, 0);
}

static OpalAsyncTask *opal_file_read(const char *path, int text) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalFileRead), opal_file_step);
    OpalFileRead *read = opal_async_frame(task);
    read->packet = calloc(1, sizeof(*read->packet));
    if (read->packet) {
        size_t n = strnlen(path, OPAL_FILE_PATH);
        if (n < OPAL_FILE_PATH) memcpy(read->packet->path, path, n + 1);
        read->packet->text = text;
    }
    opal_async_set_cold_drop(task, opal_file_drop);
    return task;
}

OpalAsyncTask *opal_async_read_contents(const char *path) { return opal_file_read(path, 0); }
OpalAsyncTask *opal_async_read_text(const char *path) { return opal_file_read(path, 1); }
