/* A scoped descriptor lives on one raw worker from open through fclose.
 * Its lifetime reservation guarantees close even under I/O saturation.
 * Only active commands occupy the shared transient executor lanes.
 * A single command owns packet.data until the worker acknowledges it; the
 * owner alone touches the cold task, its borrowed capability and RC values. */
enum { OPAL_FILE_SCOPES = 8 };
static OPAL_THREAD_LOCAL unsigned opal_file_scopes;

typedef enum { OPAL_SCOPE_OPEN, OPAL_SCOPE_READ, OPAL_SCOPE_WRITE, OPAL_SCOPE_CLOSE } OpalFileCommand;
typedef struct {
    OpalFilePacket packet;
    OpalFileCommand command;
    int writer, busy;
} OpalScopedFile;

typedef struct {
    OpalFileRequest io;
    OpalScopedFile *file;
    OpalFileCommand command;
    int writer, text, claimed, sent, converting;
} OpalScopedRequest;

static const char *opal_scoped_failure(int writer) {
    return writer ? "WriteFailureError" : "ReadFailureError";
}

static const char *opal_scoped_open(OpalScopedFile *scope, FILE **stream) {
    const char *path = scope->packet.path;
    int writer = scope->writer;
    struct opal_stat_result info;
    if (!opal_stat(path, &info)) {
        if (info.is_directory) return "IsADirectoryError";
        if (!info.is_regular) return opal_scoped_failure(writer);
    } else if (!writer || errno != ENOENT) {
        return writer ? opal_replace_error(errno) : opal_file_read_error(errno);
    }
#if OPAL_WINDOWS
    *stream = opal_fopen_regular(path, writer);
#else
    /* Do not truncate until the actual descriptor is known to be regular.
     * A path replaced with a FIFO must not block the worker waiting to open. */
    int flags = writer ? O_WRONLY | O_CREAT : O_RDONLY;
    int fd = open(path, flags | O_NONBLOCK | O_CLOEXEC | O_NOCTTY, 0666);
    if (fd < 0) return writer ? opal_replace_error(errno) : opal_file_read_error(errno);
    struct stat actual;
    if (fstat(fd, &actual) || !S_ISREG(actual.st_mode)) {
        close(fd);
        return opal_scoped_failure(writer);
    }
    if (writer && ftruncate(fd, 0)) {
        int code = errno;
        close(fd);
        return opal_replace_error(code);
    }
    *stream = fdopen(fd, writer ? "wb" : "rb");
    if (!*stream) { close(fd); return opal_scoped_failure(writer); }
#endif
    if (!*stream) return writer ? opal_replace_error(errno) : opal_file_read_error(errno);
    return NULL;
}

static const char *opal_scoped_write(OpalFilePacket *packet, FILE *stream) {
    size_t offset = 0;
    while (offset < packet->length && !opal_replace_stopped(packet)) {
        size_t count = packet->length - offset;
        if (count > OPAL_FILE_CHUNK) count = OPAL_FILE_CHUNK;
        if (fwrite(packet->data + offset, 1, count, stream) != count)
            return opal_replace_error(errno);
        offset += count;
    }
    return fflush(stream) ? opal_replace_error(errno) : NULL;
}

static OPAL_WORKER_ENTRY opal_scoped_worker(void *data) {
    OpalScopedFile *scope = data;
    OpalFilePacket *packet = &scope->packet;
    OpalWorker *worker = &packet->worker;
    FILE *stream = NULL;
    const char *error = opal_scoped_open(scope, &stream);
    for (;;) {
        opal_worker_lock(worker);
        packet->error = error;
        packet->done = 1;
        if (!stream) {
            opal_worker_unlock(worker);
            return 0;
        }
        while (packet->done) opal_worker_wait(worker, -1);
        OpalFileCommand command = scope->command;
        opal_worker_unlock(worker);
        switch (command) {
            case OPAL_SCOPE_OPEN: abort();
            case OPAL_SCOPE_READ: error = opal_file_fill(packet, stream); break;
            case OPAL_SCOPE_WRITE: error = opal_scoped_write(packet, stream); break;
            case OPAL_SCOPE_CLOSE:
                error = fclose(stream) ? opal_scoped_failure(scope->writer) : NULL;
                stream = NULL;
                break;
        }
    }
}

static void opal_scoped_drop(void *data) {
    OpalScopedRequest *request = data;
    if (request->io.input) {
        if (request->text) opal_string_release(request->io.input);
        else opal_rc_dec(request->io.input);
        request->io.input = NULL;
    }
    if (request->command == OPAL_SCOPE_OPEN && !request->sent) free(request->file);
    request->file = NULL;
}

static int32_t opal_scoped_complete(OpalScopedRequest *request, const char *error, int stop) {
    OpalScopedFile *file = request->file;
    OpalAsyncVoidResult *result = &request->io.poll.result;
    opal_file_depart(&request->io);
    if (request->claimed) {
        free(file->packet.data);
        file->packet.data = NULL;
        file->packet.length = 0;
        file->busy = 0;
    }
    if (stop && request->converting) {
        opal_string_release(result->value);
        result->value = NULL;
    }
    opal_scoped_drop(request);
    if (stop) {
        if (error) opal_async_stage_note(opal_current_task, error,
            request->command == OPAL_SCOPE_CLOSE ? OPAL_CLEANUP_NOTE : OPAL_CHILD_NOTE);
        return OPAL_ASYNC_CANCELLED;
    }
    result->error = error;
    opal_async_publish(request, result);
    return OPAL_ASYNC_DONE;
}

static void opal_scoped_submit(OpalScopedRequest *request) {
    OpalFilePacket *packet = request->io.packet;
    opal_worker_lock(&packet->worker);
    request->file->command = request->command;
    packet->stop = packet->done = 0;
    opal_worker_signal(&packet->worker);
    opal_worker_unlock(&packet->worker);
    request->sent = 1;
    request->io.poll.drain_on_stop = 1;
    opal_current_task->notify_worker_stop = opal_file_stop;
}

static int32_t opal_scoped_start(OpalScopedRequest *request) {
    OpalScopedFile *file = request->file;
    OpalFilePacket *packet = request->io.packet;
    if (request->command == OPAL_SCOPE_OPEN) {
        const char *failure = opal_scoped_failure(request->writer);
        if (!file) return opal_scoped_complete(request, failure, 0);
        if (!packet->path[0]) return opal_scoped_complete(request, "InvalidPathError", 0);
        if (!opal_file_admit(&request->io)) return OPAL_ASYNC_TIMER;
        /* Waiting for a lifetime slot held by a lexical ancestor could
         * deadlock the very scope that must release it. This is a distinct
         * checked resource limit, not transient executor saturation. */
        if (opal_file_scopes >= OPAL_FILE_SCOPES)
            return opal_scoped_complete(request, "FileScopeLimitError", 0);
        if (!opal_worker_try_start(&packet->worker, opal_scoped_worker, file))
            return opal_scoped_complete(request, failure, 0);
        ++opal_file_scopes;
        request->sent = request->io.poll.drain_on_stop = 1;
    } else {
        if (request->command != OPAL_SCOPE_CLOSE && !opal_file_admit(&request->io))
            return OPAL_ASYNC_TIMER;
        if (!request->claimed) {
            if (file->busy || (request->command != OPAL_SCOPE_CLOSE &&
                file->writer != (request->command == OPAL_SCOPE_WRITE)))
                return opal_scoped_complete(request, opal_scoped_failure(file->writer), 0);
            request->claimed = file->busy = 1;
            packet->text = request->text;
        }
        if (request->command == OPAL_SCOPE_WRITE) {
            int ready = opal_replace_copy(&request->io);
            if (ready < 0) return opal_scoped_complete(request, "WriteFailureError", 0);
            if (!ready) return OPAL_ASYNC_YIELD;
        }
        opal_scoped_submit(request);
    }
    return OPAL_ASYNC_TIMER;
}

static int32_t opal_scoped_file_step(void *data) {
    OpalScopedRequest *request = data;
    OpalFilePacket *packet = request->io.packet;
    OpalAsyncTimer *poll = &request->io.poll;
    int stop = opal_async_cancel_requested();
    poll->armed = 0;
    poll->duration = 2;
    if (!request->sent) {
        if (stop && request->command != OPAL_SCOPE_CLOSE) return opal_scoped_complete(request, NULL, 1);
        return opal_scoped_start(request);
    }
    if (!request->converting) {
        opal_worker_lock(&packet->worker);
        if (stop) packet->stop = 1;
        int done = packet->done;
        opal_worker_unlock(&packet->worker);
        if (!done) return OPAL_ASYNC_TIMER;
        opal_current_task->notify_worker_stop = NULL;
        if (request->command == OPAL_SCOPE_OPEN && !packet->error) {
            if (stop) {
                /* The descriptor was acquired after cancellation. Join its
                 * close here; the caller has no registered obligation yet. */
                request->command = OPAL_SCOPE_CLOSE;
                opal_scoped_submit(request);
                return OPAL_ASYNC_TIMER;
            }
            poll->result.value = request->file;
        } else if (request->command == OPAL_SCOPE_OPEN || request->command == OPAL_SCOPE_CLOSE) {
            opal_worker_join(&packet->worker);
            --opal_file_scopes;
            const char *error = packet->error;
            free(request->file);
            request->file = NULL;
            request->io.packet = NULL;
            request->claimed = 0;
            return opal_scoped_complete(request, error, stop);
        }
        if (stop || packet->error || request->command != OPAL_SCOPE_READ)
            return opal_scoped_complete(request, packet->error, stop);
        poll->result.value = opal_std_string_alloc_private(packet->length + 1);
        if (!poll->result.value) return opal_scoped_complete(request, "ReadFailureError", 0);
        request->converting = 1;
    }
    if (stop) return opal_scoped_complete(request, NULL, 1);
    size_t offset = request->io.copied;
    size_t n = packet->length - offset;
    if (n > OPAL_FILE_CHUNK) n = OPAL_FILE_CHUNK;
    char *text = poll->result.value;
    if (n) memcpy(text + offset, packet->data + offset, n);
    request->io.copied += n;
    if (request->io.copied < packet->length) return OPAL_ASYNC_YIELD;
    text[packet->length] = 0;
    return opal_scoped_complete(request, NULL, 0);
}

static OpalAsyncTask *opal_scoped_request(OpalScopedFile *file, OpalFileCommand command,
                                         int text, void *input) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalScopedRequest), opal_scoped_file_step);
    OpalScopedRequest *request = opal_async_frame(task);
    request->file = file;
    request->io.packet = file ? &file->packet : NULL;
    request->command = command;
    request->text = text;
    if (input) {
        if (text) {
            opal_async_pin_string(task, input);
            opal_string_retain(input);
        } else opal_rc_inc(input);
        request->io.input = input;
    }
    opal_async_set_cold_drop(task, opal_scoped_drop);
    return task;
}

static OpalAsyncTask *opal_scoped_acquire(const char *path, int writer) {
    OpalScopedFile *file = calloc(1, sizeof(*file));
    if (file) {
        size_t length = strnlen(path, OPAL_FILE_PATH);
        if (length < OPAL_FILE_PATH) memcpy(file->packet.path, path, length + 1);
        file->writer = writer;
    }
    OpalAsyncTask *task = opal_scoped_request(file, OPAL_SCOPE_OPEN, 0, NULL);
    ((OpalScopedRequest *)opal_async_frame(task))->writer = writer;
    return task;
}

OpalAsyncTask *opal_async_open_reader(const char *path) { return opal_scoped_acquire(path, 0); }
OpalAsyncTask *opal_async_open_writer(const char *path) { return opal_scoped_acquire(path, 1); }
OpalAsyncTask *opal_std_file_read_text(OpalScopedFile *file) {
    return opal_scoped_request(file, OPAL_SCOPE_READ, 1, NULL);
}
OpalAsyncTask *opal_std_file_write_text(OpalScopedFile *file, char *text) {
    return opal_scoped_request(file, OPAL_SCOPE_WRITE, 1, text);
}
OpalAsyncTask *opal_std_file_write_bytes(OpalScopedFile *file, OpalBytes *bytes) {
    return opal_scoped_request(file, OPAL_SCOPE_WRITE, 0, bytes);
}
OpalAsyncTask *opal_std_file_close(OpalScopedFile *file) {
    return opal_scoped_request(file, OPAL_SCOPE_CLOSE, 0, NULL);
}

/* The shielded compiler continuation is the sole observer. Transfer error
 * provenance before releasing the task that pinned the worker provider. */
const char *opal_std_async_end_close(OpalAsyncTask *close) {
    OpalAsyncVoidResult *result = opal_std_async_take_checked(close, offsetof(OpalAsyncVoidResult, error));
    const char *error = result->error;
    opal_async_release(close);
    return error;
}
