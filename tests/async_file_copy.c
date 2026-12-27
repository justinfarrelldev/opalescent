/* Instrument only the separately linked copy fixture. The two streams are
 * opened and closed sequentially by different workers. Classify on each
 * descriptor, not by file name or an unsynchronized global FILE pointer. */
#include <assert.h>

static int inject(const char *fault) {
    const char *mode = getenv("FILE_FAULT");
    return mode && !strcmp(mode, fault);
}

static int writer(FILE *file) {
    int flags = fcntl(fileno(file), F_GETFL);
    assert(flags != -1);
    return (flags & O_ACCMODE) == O_WRONLY;
}

size_t __real_fwrite(const void *, size_t, size_t, FILE *);
size_t __wrap_fwrite(const void *p, size_t size, size_t count, FILE *file) {
    if (file != stdout && file != stderr && inject("all") && writer(file)) {
        errno = ENOSPC;
        return 0;
    }
    return __real_fwrite(p, size, count, file);
}

int __real_fclose(FILE *);
int __wrap_fclose(FILE *file) {
    int failed = inject("all") || inject("closes") || (inject("reader") && !writer(file)) ||
        (getenv("FAIL_LATE_CLOSE") && inject(writer(file) ? "late-writer" : "late-reader"));
    int status = __real_fclose(file);
    if (!failed) return status;
    errno = EIO;
    return EOF;
}

static int delivered, closed, injected;
int32_t __wrap_opal_async_child_cancelled(OpalAsyncTask *task) {
    if (task->resume == opal_scoped_file_step && !task->cancelled) {
        OpalScopedRequest *request = opal_async_frame(task);
        if (request->command == OPAL_SCOPE_OPEN && request->io.poll.result.value) {
            ++delivered;
            if (inject(delivered == 1 ? "late-reader" : "late-writer")) {
                injected = 1;
                opal_async_request_stop(opal_current_task);
            }
        }
    }
    return opal_async_child_cancelled(task);
}

OpalAsyncTask *__wrap_opal_std_file_close(OpalScopedFile *scope) {
    assert(opal_current_task->shield_depth && !scope->busy);
    assert(scope->writer == (delivered == 2 && closed == 0));
    ++closed;
    return opal_std_file_close(scope);
}

__attribute__((destructor)) static void check_files(void) {
    assert(delivered && delivered == closed && !opal_file_scopes && !opal_file_active);
    assert(!opal_file_head && !opal_file_tail);
    assert(injected == (inject("late-reader") || inject("late-writer")));
    fprintf(stderr, "scoped files closed: %d\n", closed);
}
