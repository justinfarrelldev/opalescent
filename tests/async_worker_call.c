/* Drive worker calls through the real cold-drop, timer and observation ABI. */
#define _GNU_SOURCE
#define OPAL_WORK_DOMAINS
#include <assert.h>
#include <stdatomic.h>
#include "../runtime/opal_runtime.h"
#include "../runtime/opal_error.c"
#include "../runtime/opal_async.c"

static OPAL_THREAD_LOCAL int owner;
static void describe(void *packet) {
    assert(!owner && !opal_running_queue && opal_active_work);
    assert(opal_std_work_word(packet, 0) == 42);
    char *text = opal_std_work_text(packet, 1);
    assert(!strcmp(text, "answer") && opal_runtime_live_heap_bytes());
    /* Return a second share, not a borrow into the imported inputs. */
    opal_std_work_return_text(packet, opal_string_retain(text));
}

static void refuse(void *packet) {
    char *error = opal_error_source("Rejected", "RecordError");
    opal_error_suppress_owned(error, opal_error_new("Cleanup"));
    opal_std_work_return_error(packet, error);
}

static atomic_int entered, unwound;
static void poll_until_stopped(void *packet) {
    (void)packet;
    assert(!opal_async_helper_poll());
    atomic_store(&entered, 1);
    while (!opal_async_helper_poll()) {}
    assert(opal_async_helper_stopped());
    atomic_store(&unwound, 1);
}

static OpalAsyncTask *make_call(void) {
    OpalAsyncTask *task = opal_std_work_new(describe, 2, 0);
    char *source = opal_error_duplicate_text("answer");
    opal_std_work_capture_word(task, 0, 42);
    opal_std_work_capture_text(task, 1, source);
    opal_string_release(source);
    return task;
}

static void echo(void *packet) {
    char *text = opal_std_work_text(packet, 0);
    assert(strlen(text) == OPAL_WORK_CHUNK * 3);
    opal_std_work_return_text(packet, opal_string_retain(text));
}

/* Interrupt each owner-side transfer pass. No partial string may reach
 * the user or the worker, even when the final packet is already joined. */
static void partial(int after_join) {
    OpalAsyncTask *job = opal_std_work_new(echo, 1, 0);
    char *value = opal_string_alloc(OPAL_WORK_CHUNK * 3 + 1);
    memset(value, 'x', OPAL_WORK_CHUNK * 3);
    opal_std_work_capture_text(job, 0, value);
    opal_string_release(value);
    OpalWorkRequest *request = opal_async_frame(job);
    job->state = OPAL_RUNNING;
    opal_current_task = job;
    while (!request->copied || request->joined != after_join) {
        int action = opal_async_dispatch(job);
        assert(action == OPAL_ASYNC_YIELD || action == OPAL_ASYNC_TIMER);
    }
    assert(request->copied == OPAL_WORK_CHUNK && !job->result);
    opal_async_request_stop(job);
    opal_current_task = NULL;
    opal_async_run(job);
    assert(job->cancelled && !job->result && !request->packet);
    opal_async_release(job);
    assert(!opal_runtime_live_heap_bytes());
}

int main(void) {
    owner = 1;
    partial(0);
    partial(1);
    opal_async_drop_cold(make_call());
    assert(!opal_runtime_live_heap_bytes() && !opal_cpu_pool.width);
    OpalAsyncTask *task = make_call();
    opal_async_run(task);
    char **out = opal_async_take(task);
    assert(!strcmp(*out, "answer"));
    opal_string_release(*out);
    opal_async_release(task);
    assert(!opal_cpu_pool.width && !opal_runtime_live_heap_bytes());

    task = opal_std_work_new(refuse, 0, 1);
    opal_async_run_virtual(task);
    OpalAsyncVoidResult *result = opal_async_take(task);
    assert(opal_error_is_source(result->error, "RecordError", "Rejected"));
    assert(error_suppressed_length(result->error) == 1);
    opal_string_release((char *)result->error);
    opal_async_release(task);
    assert(!opal_blocking_pool.width && !opal_runtime_live_heap_bytes());

    task = opal_std_work_new(poll_until_stopped, 0, 0);
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    assert(opal_async_dispatch(task) == OPAL_ASYNC_TIMER);
    while (!atomic_load(&entered)) {}
    opal_async_request_stop(task);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    opal_async_run(task);
    assert(task->cancelled && !task->result && !opal_cpu_pool.width && atomic_load(&unwound));
    opal_async_release(task);
    assert(!opal_runtime_live_heap_bytes());
    return 0;
}
