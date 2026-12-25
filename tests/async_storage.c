/* Included only by the standalone sanitizer fixture. Exercise cancellation
 * before publication at the first, middle and final owner-copy boundaries. */
#include <assert.h>

/* Hold the first worker at the read until the owner requests stop. */
static pthread_mutex_t gate = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t event = PTHREAD_COND_INITIALIZER;
static int blocked, arrived;
size_t __real_fread(void *, size_t, size_t, FILE *);
size_t __wrap_fread(void *buffer, size_t width, size_t count, FILE *file) {
    pthread_mutex_lock(&gate);
    if (blocked) {
        arrived = 1;
        pthread_cond_signal(&event);
        while (blocked) pthread_cond_wait(&event, &gate);
    }
    pthread_mutex_unlock(&gate);
    return __real_fread(buffer, width, count, file);
}

static void stop_copy(const char *path, int text, size_t prefix) {
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *task = opal_file_read(path, text);
    OpalFileRead *read = opal_async_frame(task);
    opal_running_queue = &queue;
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    blocked = prefix == 0;
    arrived = 0;
    int action = opal_file_step(read);
    while (read->copied < prefix) {
        assert(action == OPAL_ASYNC_TIMER || action == OPAL_ASYNC_YIELD);
        action = opal_file_step(read);
    }
    assert(read->copied == prefix);
    assert(opal_file_active == 1 && !task->result);
    task->stop_requested = 1;
    if (!prefix) {
        pthread_mutex_lock(&gate);
        while (!arrived) pthread_cond_wait(&event, &gate);
        assert(opal_file_step(read) == OPAL_ASYNC_TIMER && opal_file_active == 1);
        blocked = 0;
        pthread_cond_signal(&event);
        pthread_mutex_unlock(&gate);
    }
    do { action = opal_file_step(read); } while (action == OPAL_ASYNC_TIMER);
    assert(action == OPAL_ASYNC_CANCELLED && !opal_file_active && !task->result);
    assert(!read->packet && !read->poll.result.value);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    task->state = OPAL_COMPLETE;
    task->cancelled = 1;
    opal_async_release(task);
}

int __real_main(int, char **);
int __wrap_main(int argc, char **argv) {
    assert(argc == 2);
    for (int text = 0; text <= 1; ++text) {
        stop_copy(argv[1], text, 0);
        stop_copy(argv[1], text, OPAL_FILE_CHUNK);
        stop_copy(argv[1], text, 2 * OPAL_FILE_CHUNK);
    }
    int status = __real_main(argc, argv);
    assert(!opal_file_active);
    fputs("storage owners retired\n", stderr);
    return status;
}
