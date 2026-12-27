/* Filesystem jobs own raw packets, not generated frames or Perceus values.
 * A slot remains reserved through join and conversion, so completed reads
 * cannot accumulate an unbounded backlog of unconsumed native buffers. */
enum { OPAL_FILE_LANES = 4, OPAL_FILE_PATH = 4096, OPAL_FILE_LIMIT = 16 * 1024 * 1024,
       OPAL_FILE_CHUNK = 65536 };
static OPAL_THREAD_LOCAL unsigned opal_file_active;
typedef enum { OPAL_FILE_READ, OPAL_FILE_REPLACE, OPAL_FILE_EXISTS } OpalFileOperation;

typedef struct {
    OpalWorker worker;
    char path[OPAL_FILE_PATH];
    OpalFileOperation operation;
    int text, exists, stop, done;
    unsigned char *data;
    size_t length;
    const char *error;
    /* Raw static names only, reported on the owner after joining. */
    const char *close_error, *unlink_error;
} OpalFilePacket;

typedef struct OpalFileRequest {
    OpalAsyncTimer poll;
    struct OpalFileRequest *previous, *next;
    OpalFilePacket *packet;
    OpalFileOperation operation;
    FsBooleanResult presence;
    size_t copied;
    void *input;
    int admitted, launched, joined, waiting;
} OpalFileRequest;

/* Intrusive FIFO: retain only the already-owned cold inputs while waiting.
 * A timer must return through the request on stop, not bypass its destructor
 * via the packetless cancellation path used by ordinary sleeps. */
static OPAL_THREAD_LOCAL OpalFileRequest *opal_file_head, *opal_file_tail;

static void opal_file_unlink(OpalFileRequest *io) {
    if (!io->waiting) return;
    if (io->previous) io->previous->next = io->next;
    else opal_file_head = io->next;
    if (io->next) io->next->previous = io->previous;
    else opal_file_tail = io->previous;
    io->previous = io->next = NULL;
    io->waiting = 0;
}

static int opal_file_admit(OpalFileRequest *io) {
    if (io->admitted) return 1;
    if (opal_file_active >= OPAL_FILE_LANES || (opal_file_head && opal_file_head != io)) {
        if (!io->waiting) {
            io->waiting = 1;
            io->previous = opal_file_tail;
            if (opal_file_tail) opal_file_tail->next = io;
            else opal_file_head = io;
            opal_file_tail = io;
        }
        io->poll.armed = 0;
        io->poll.drain_on_stop = 1;
        io->poll.duration = 2;
        return 0;
    }
    opal_file_unlink(io);
    ++opal_file_active;
    io->admitted = 1;
    return 1;
}

static void opal_file_depart(OpalFileRequest *io) {
    opal_file_unlink(io);
    if (io->admitted) --opal_file_active;
    io->admitted = 0;
}

#include "opal_async_replace.h"

#ifdef OPAL_VIRTUAL_TEST_REPLAY
/* One native attempt per process. Consume on owner-side activation, never
 * in a worker thread, on construction, or for an unrelated file operation. */
static OPAL_THREAD_LOCAL struct {
    char path[OPAL_FILE_PATH];
    OpalFileOperation operation;
    const char *error;
} opal_storage_script;

OpalAsyncVoidResult script_storage(const char *path, const char *error) {
    size_t length = strnlen(path, OPAL_FILE_PATH);
    if (!length || length == OPAL_FILE_PATH || opal_storage_script.error)
        return (OpalAsyncVoidResult){NULL, "InvalidStorageScriptError"};
    if (!strncmp(error, "FilesystemFullError", sizeof("FilesystemFullError"))) {
        opal_storage_script.operation = OPAL_FILE_REPLACE;
        opal_storage_script.error = "FilesystemFullError";
    } else if (!strncmp(error, "PermissionDeniedError", sizeof("PermissionDeniedError"))) {
        opal_storage_script.operation = OPAL_FILE_READ;
        opal_storage_script.error = "PermissionDeniedError";
    } else return (OpalAsyncVoidResult){NULL, "InvalidStorageScriptError"};
    memcpy(opal_storage_script.path, path, length + 1);
    return (OpalAsyncVoidResult){0};
}
#endif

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
    FILE *file = opal_fopen_regular(packet->path, 0);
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

static void opal_file_stop(void *data);
#include "opal_scoped_file.h"

static OPAL_WORKER_ENTRY opal_file_worker(void *data) {
    OpalFilePacket *packet = data;
    switch (packet->operation) {
        case OPAL_FILE_EXISTS: {
            struct opal_stat_result info;
            if (!opal_stat(packet->path, &info)) packet->exists = 1;
            else if (errno != ENOENT) packet->error = opal_file_read_error(errno);
            break;
        }
        case OPAL_FILE_REPLACE: packet->error = opal_replace_raw(packet); break;
        case OPAL_FILE_READ: packet->error = opal_file_read_raw(packet); break;
    }
    opal_worker_lock(&packet->worker);
    packet->done = 1;
    opal_worker_unlock(&packet->worker);
    return 0;
}

static void opal_file_drop(void *data) {
    OpalFileRequest *read = data;
    if (read->input) {
        if (read->packet->text) opal_string_release(read->input);
        else opal_rc_dec(read->input);
        read->input = NULL;
    }
    if (read->packet) free(read->packet->data);
    free(read->packet);
    read->packet = NULL;
}

static int32_t opal_file_finish(OpalFileRequest *read, const char *error, int stop) {
    opal_file_depart(read);
    if (stop && read->poll.result.value) {
        if (read->packet->text) opal_string_release(read->poll.result.value);
        else opal_rc_dec(read->poll.result.value);
        read->poll.result.value = NULL;
    }
    /* A joined worker can have failed after its last stop check. Preserve
     * that outcome once, never the placeholder used before launch. */
    if (read->joined) {
        if (stop && error) opal_async_stage_note(opal_current_task, error, OPAL_CHILD_NOTE);
        if (read->packet->close_error) opal_async_suppress_cleanup(read->packet->close_error);
        if (read->packet->unlink_error) opal_async_suppress_cleanup(read->packet->unlink_error);
        if (!stop && error) error = opal_async_finish_error((char *)error);
    }
    opal_file_drop(read);
    if (stop) return OPAL_ASYNC_CANCELLED;
    if (read->operation == OPAL_FILE_EXISTS) {
        read->presence.error = error;
        opal_async_publish(read, &read->presence);
    } else {
        read->poll.result.error = error;
        opal_async_publish(read, &read->poll.result);
    }
    return OPAL_ASYNC_DONE;
}

/* Keep the notification installed even between a poll timer firing and
 * its ready task running. Only the owner installs/removes this callback. */
static void opal_file_stop(void *data) {
    OpalFilePacket *packet = ((OpalFileRequest *)data)->packet;
    opal_worker_lock(&packet->worker);
    packet->stop = 1;
    opal_worker_unlock(&packet->worker);
}

static int32_t opal_file_step(void *data) {
    OpalFileRequest *read = data;
    OpalFilePacket *packet = read->packet;
    OpalAsyncTimer *timer = &read->poll;
    int stop = opal_async_cancel_requested();
    if (!read->launched) {
        if (!packet || stop) return opal_file_finish(read, timer->result.error, stop);
        if (!packet->path[0]) return opal_file_finish(read, "InvalidPathError", 0);
        if (!read->admitted) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
            if (!read->waiting && opal_storage_script.error && packet->operation == opal_storage_script.operation &&
                !strcmp(packet->path, opal_storage_script.path)) {
                const char *failure = opal_storage_script.error;
                opal_storage_script.error = NULL;
                return opal_file_finish(read, failure, 0);
            }
#endif
            if (!opal_file_admit(read)) return OPAL_ASYNC_TIMER;
        }
        if (packet->operation == OPAL_FILE_REPLACE) {
            int prepared = opal_replace_copy(read);
            if (prepared < 0) return opal_file_finish(read, "WriteFailureError", 0);
            if (!prepared) return OPAL_ASYNC_YIELD;
        }
        if (!opal_worker_try_start(&packet->worker, opal_file_worker, packet))
            return opal_file_finish(read, timer->result.error, 0);
        opal_current_task->notify_worker_stop = opal_file_stop;
        read->launched = timer->drain_on_stop = 1;
    }
    if (!read->joined) {
        opal_worker_lock(&packet->worker);
        if (stop) packet->stop = 1;
        int done = packet->done;
        opal_worker_unlock(&packet->worker);
        if (!done) {
            timer->armed = 0;
            timer->duration = 2;
            return OPAL_ASYNC_TIMER;
        }
        opal_current_task->notify_worker_stop = NULL;
        opal_worker_join(&packet->worker);
        read->joined = 1;
        if (packet->operation == OPAL_FILE_EXISTS) read->presence.value = (int8_t)packet->exists;
        if (packet->error || stop || packet->operation != OPAL_FILE_READ)
            return opal_file_finish(read, packet->error, stop);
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

static OpalAsyncTask *opal_file_request(const char *path, OpalFileOperation operation, int text, void *input) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalFileRequest), opal_file_step);
    task->storage_job = 1;
    OpalFileRequest *read = opal_async_frame(task);
    read->operation = operation;
    read->poll.result.error = operation == OPAL_FILE_REPLACE ? "WriteFailureError" : "ReadFailureError";
    read->packet = calloc(1, sizeof(*read->packet));
    if (read->packet) {
        size_t n = strnlen(path, OPAL_FILE_PATH);
        if (n < OPAL_FILE_PATH) memcpy(read->packet->path, path, n + 1);
        read->packet->text = text;
        read->packet->operation = operation;
        if (input) {
            if (text) {
                opal_async_pin_string(task, input);
                opal_string_retain(input);
            } else opal_rc_inc(input);
            read->input = input;
        }
    }
    opal_async_set_cold_drop(task, opal_file_drop);
    return task;
}

OpalAsyncTask *opal_async_path_exists(const char *path) {
    return opal_file_request(path, OPAL_FILE_EXISTS, 0, NULL);
}
OpalAsyncTask *opal_async_read_contents(const char *path) {
    return opal_file_request(path, OPAL_FILE_READ, 0, NULL);
}
OpalAsyncTask *opal_async_read_text(const char *path) {
    return opal_file_request(path, OPAL_FILE_READ, 1, NULL);
}
OpalAsyncTask *opal_async_write_contents_atomic(const char *path, OpalBytes *data) {
    return opal_file_request(path, OPAL_FILE_REPLACE, 0, data);
}
OpalAsyncTask *opal_async_write_text_atomic(const char *path, char *text) {
    return opal_file_request(path, OPAL_FILE_REPLACE, 1, text);
}
