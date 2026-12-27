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

int __real_rename(const char *, const char *);
int __wrap_rename(const char *from, const char *to) {
    if (blocked == FAILED_RENAME_GATE) {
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
        assert(task->suppressed && task->suppressed->count == 1);
        assert(!strcmp(task->suppressed->names[0], "FilesystemFullError"));
    } else assert(!task->suppressed);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    task->state = OPAL_COMPLETE;
    task->cancelled = 1;
    opal_async_release(task);
}

#include "async_file_scope.h"

int __real_main(int, char **);
int __wrap_main(int argc, char **argv) {
    assert(argc == 3);
    check_input_lease();
    file_scope(argv[1], argv[2]);
    for (int text = 0; text <= 1; ++text) {
        stop_copy(opal_file_request(argv[1], OPAL_FILE_READ, text, NULL), READ_GATE, 0);
        stop_copy(opal_file_request(argv[1], OPAL_FILE_READ, text, NULL), 0, OPAL_FILE_CHUNK);
        stop_copy(opal_file_request(argv[1], OPAL_FILE_READ, text, NULL), 0, 2 * OPAL_FILE_CHUNK);
    }
    FILE *old = fopen(argv[2], "wb");
    assert(old && fputs("old", old) >= 0 && !fclose(old));
    for (int point = WRITE_GATE; point <= PUBLISHED_GATE; ++point) {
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
