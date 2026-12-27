/* Included only by the standalone sanitizer fixture. Exercise cancellation
 * before publication at the first, middle and final owner-copy boundaries. */
#include <assert.h>
#include "async_input_lease.c"

/* Hold the first worker at the read until the owner requests stop. */
static pthread_mutex_t gate = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t event = PTHREAD_COND_INITIALIZER;
enum { READ_GATE = 1, WRITE_GATE, FAILED_RENAME_GATE, PUBLISHED_GATE, OPEN_GATE };
static int blocked, arrived;
static void at_gate(int point) {
    pthread_mutex_lock(&gate);
    if (blocked == point) {
        arrived = 1;
        pthread_cond_signal(&event);
        while (blocked) pthread_cond_wait(&event, &gate);
    }
    pthread_mutex_unlock(&gate);
}

size_t __real_fread(void *, size_t, size_t, FILE *);
size_t __wrap_fread(void *buffer, size_t width, size_t count, FILE *file) {
    at_gate(READ_GATE);
    return __real_fread(buffer, width, count, file);
}

size_t __real_fwrite(const void *, size_t, size_t, FILE *);
size_t __wrap_fwrite(const void *buffer, size_t width, size_t count, FILE *file) {
    size_t n = __real_fwrite(buffer, width, count, file);
    at_gate(WRITE_GATE);
    return n;
}

static int fail_unlink, fail_rename;
static char stranded[OPAL_FILE_PATH + 40];
int __real_unlink(const char *);
int __wrap_unlink(const char *path) {
    if (!fail_unlink) return __real_unlink(path);
    assert(!stranded[0] && strlen(path) < sizeof(stranded));
    strcpy(stranded, path);
    errno = EACCES;
    return -1;
}

int __real_rename(const char *, const char *);
int __wrap_rename(const char *from, const char *to) {
    if (fail_rename || blocked == FAILED_RENAME_GATE) {
        at_gate(FAILED_RENAME_GATE);
        errno = ENOSPC;
        return -1;
    }
    int result = __real_rename(from, to);
    at_gate(PUBLISHED_GATE);
    return result;
}

static void stop_copy(OpalAsyncTask *task, int point, size_t prefix) {
    OpalAsyncQueue queue = {0};
    OpalFileRequest *read = opal_async_frame(task);
    opal_running_queue = &queue;
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    blocked = point;
    arrived = 0;
    int action = opal_file_step(read);
    while (read->copied < prefix) {
        assert(action == OPAL_ASYNC_TIMER || action == OPAL_ASYNC_YIELD);
        action = opal_file_step(read);
    }
    if (!point || point == READ_GATE) assert(read->copied == prefix);
    assert(opal_file_active == 1 && !task->result);
    if (point) {
        pthread_mutex_lock(&gate);
        while (!arrived) pthread_cond_wait(&event, &gate);
        opal_async_request_stop(task);
        assert(action == OPAL_ASYNC_TIMER && opal_file_active == 1);
        blocked = 0;
        pthread_cond_signal(&event);
        pthread_mutex_unlock(&gate);
        // The worker reaches its commit decision before the next owner poll.
        for (;;) {
            opal_worker_lock(&read->packet->worker);
            int done = read->packet->done;
            opal_worker_unlock(&read->packet->worker);
            if (done) break;
            sched_yield();
        }
    } else opal_async_request_stop(task);
    do { action = opal_file_step(read); } while (action == OPAL_ASYNC_TIMER);
    assert(action == OPAL_ASYNC_CANCELLED && !opal_file_active && !task->result);
    assert(!read->packet && !read->poll.result.value);
    if (point == FAILED_RENAME_GATE) {
        assert(task->suppressed && task->suppressed->count == (fail_unlink ? 2 : 1));
        assert(!strcmp(task->suppressed->names[0], "FilesystemFullError"));
    } else if (fail_unlink) assert(task->suppressed && task->suppressed->count == 1);
    else assert(!task->suppressed);
    if (fail_unlink) {
        assert(!strcmp(task->suppressed->names[point == FAILED_RENAME_GATE], "PermissionDeniedError"));
        assert(stranded[0] && !__real_unlink(stranded));
        stranded[0] = 0;
    }
    opal_current_task = NULL;
    opal_running_queue = NULL;
    task->state = OPAL_COMPLETE;
    task->cancelled = 1;
    opal_async_release(task);
}

static void failed_cleanup(const char *destination) {
    fail_rename = fail_unlink = 1;
    OpalAsyncTask *save = opal_async_write_text_atomic(destination, "unpublished");
    opal_async_run(save);
    OpalAsyncVoidResult *outcome = opal_async_take(save);
    assert(!strcmp(outcome->error, "FilesystemFullError"));
    assert(error_suppressed_length(outcome->error) == 1);
    FsStringResult note = error_suppressed_at(outcome->error, 0);
    assert(!strcmp(note.value, "PermissionDeniedError"));
    opal_string_release(note.value);
    OpalErrorMeta *meta = NULL;
    char *primary = opal_error_clone_identity("SupervisorFailure", &meta);
    opal_error_suppress_owned(primary, (char *)outcome->error);
    assert(opal_std_entry_status(primary) == 1);
    opal_async_release(save);
    assert(stranded[0] && !__real_unlink(stranded));
    stranded[0] = 0;
    fail_rename = fail_unlink = 0;
}

#include "async_file_scope.h"

/* The storage worker has joined and published both failure identities,
 * but generated code has not taken the outcome from the child yet. */
static int stop_delivery;
int32_t __wrap_opal_async_child_cancelled(OpalAsyncTask *task) {
    if (stop_delivery && task->resume == opal_file_step && task->result) {
        OpalAsyncVoidResult *result = task->result;
        if (result->error) {
            assert(task->state == OPAL_COMPLETE && !strcmp(result->error, "FilesystemFullError"));
            assert(error_suppressed_length(result->error) == 1);
            stop_delivery = 0;
            opal_async_request_stop(opal_current_task);
        }
    }
    return opal_async_child_cancelled(task);
}

/* A cancelled standalone entry exits directly after its report. */
__attribute__((destructor)) static void remove_stranded(void) {
    if (getenv("STOP_STORAGE_DELIVERY"))
        assert(!stop_delivery && stranded[0] && !__real_unlink(stranded));
}

int __real_main(int, char **);
int __wrap_main(int argc, char **argv) {
    assert(argc == 3);
    if (getenv("STOP_STORAGE_DELIVERY")) {
        fail_rename = fail_unlink = stop_delivery = 1;
        return __real_main(argc, argv);
    }
    check_input_lease();
    file_scope(argv[1], argv[2]);
    for (int text = 0; text <= 1; ++text) {
        stop_copy(opal_file_request(argv[1], OPAL_FILE_READ, text, NULL), READ_GATE, 0);
        stop_copy(opal_file_request(argv[1], OPAL_FILE_READ, text, NULL), 0, OPAL_FILE_CHUNK);
        stop_copy(opal_file_request(argv[1], OPAL_FILE_READ, text, NULL), 0, 2 * OPAL_FILE_CHUNK);
    }
    FILE *old = fopen(argv[2], "wb");
    assert(old && fputs("old", old) >= 0 && !fclose(old));
    failed_cleanup(argv[2]);
    for (int point = WRITE_GATE; point <= PUBLISHED_GATE; ++point) {
        if (point != PUBLISHED_GATE) {
            fail_unlink = 1;
            stop_copy(opal_async_write_text_atomic(argv[2], "new"), point, 0);
            fail_unlink = 0;
        }
        stop_copy(opal_async_write_text_atomic(argv[2], "new"), point, 0);
        FILE *check = fopen(argv[2], "rb");
        char content[4] = {0};
        assert(check && fread(content, 1, sizeof(content), check) == 3 && !fclose(check));
        assert(!strcmp(content, point == PUBLISHED_GATE ? "new" : "old"));
    }
    void *module = dlopen("./provider.so", RTLD_NOW);
    assert(module);
    char *(*literal)(void) = dlsym(module, "provider_text");
    assert(literal);
    OpalAsyncTask *cold = opal_async_write_text_atomic(argv[2], literal());
    assert(dlclose(module) == 0);
    void *pin = dlopen("./provider.so", RTLD_NOW | RTLD_NOLOAD);
    assert(pin && dlclose(pin) == 0);
    stop_copy(cold, WRITE_GATE, 0);
    assert(!dlopen("./provider.so", RTLD_NOW | RTLD_NOLOAD));
    int status = __real_main(argc, argv);
    assert(!opal_file_active);
    fputs("storage owners retired\n", stderr);
    return status;
}
