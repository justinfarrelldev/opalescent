/* Audit the managed Bytes wrappers, not the atomic shared backing. The
 * runtime and RC implementation are separate TUs so --wrap also observes
 * retains and drops inside the worker-call runtime. */
#define _GNU_SOURCE
#define OPAL_WORK_DOMAINS
#include <assert.h>
#include "../runtime/opal_runtime.h"
#include "../runtime/opal_error.c"
#include "async_scheduler_fixture.h"

typedef void DropChildren(void *, void ***, size_t *, size_t *);
void *__real_opal_rc_alloc_tracked(size_t, DropChildren *, OpalRcDebugCounterKind);
void *__real_opal_std_rc_alloc_bytes_buffer(size_t);
void __real_opal_rc_inc(void *);
void __real_opal_rc_dec(void *);

static pthread_mutex_t view_lock = PTHREAD_MUTEX_INITIALIZER;
static struct { const void *view; pthread_t domain; } live_views[8];
static unsigned worker_retains, worker_drops;

static void record_view(void *view) {
    assert(view && !pthread_mutex_lock(&view_lock));
    size_t i = 0;
    while (i < sizeof(live_views) / sizeof(*live_views) && live_views[i].view) ++i;
    assert(i < sizeof(live_views) / sizeof(*live_views));
    live_views[i].view = view;
    live_views[i].domain = pthread_self();
    assert(!pthread_mutex_unlock(&view_lock));
}

void *__wrap_opal_rc_alloc_tracked(size_t bytes, DropChildren *drop, OpalRcDebugCounterKind kind) {
    void *view = __real_opal_rc_alloc_tracked(bytes, drop, kind);
    if (kind == OPAL_RC_DEBUG_COUNTER_BYTES) record_view(view);
    return view;
}

void *__wrap_opal_std_rc_alloc_bytes_buffer(size_t bytes) {
    void *view = __real_opal_std_rc_alloc_bytes_buffer(bytes);
    record_view(view);
    return view;
}

static int check_view(const void *view, int drop) {
    int found = 0;
    assert(!pthread_mutex_lock(&view_lock));
    for (size_t i = 0; view && i < sizeof(live_views) / sizeof(*live_views); ++i) {
        if (live_views[i].view != view) continue;
        assert(pthread_equal(live_views[i].domain, pthread_self()));
        if (drop && ((const OpalRcHeader *)view - 1)->refcount == 1) live_views[i].view = NULL;
        found = 1;
        break;
    }
    assert(!pthread_mutex_unlock(&view_lock));
    return found;
}

void __wrap_opal_rc_inc(void *view) {
    if (check_view(view, 0) && opal_active_work) ++worker_retains;
    __real_opal_rc_inc(view);
}

void __wrap_opal_rc_dec(void *view) {
    if (check_view(view, 1) && opal_active_work) ++worker_drops;
    __real_opal_rc_dec(view);
}

static const uint8_t sample[] = {0, 10, 0, 255, 10};
/* Only compare the owner addresses on the worker; never dereference them. */
static const OpalBytes *owner_view;
static const uint8_t *owner_data;
static const OpalSharedBuffer *shared_backing;

static void check_sample(const OpalBytes *view) {
    assert(view->length == sizeof(sample) && !memcmp(view->data, sample, sizeof(sample)));
}

static void check_import(void *raw) {
    OpalWorkView *view = raw;
    OpalBytes *input = opal_std_work_bytes(view, 0);
    const OpalWorkSlot *slot = &view->packet->inputs[0];
    assert(opal_active_work && !opal_running_queue);
    assert(input != owner_view && check_view(input, 0));
    assert(opal_shared_backing(input) == shared_backing && slot->shared == shared_backing);
    if (shared_backing) assert(input->data == owner_data && !slot->bytes);
    else assert(input->data != owner_data && slot->bytes && (const void *)slot->bytes != owner_data);
    check_sample(input);
    if (opal_std_work_word(view, 1)) {
        char *error = opal_error_source("RejectedBytes", "WorkerBytesError");
        opal_error_suppress_owned(error, opal_error_new("WorkerCleanup"));
        opal_std_work_return_error(view, error);
    } else {
        opal_rc_inc(input);
        opal_std_work_return_bytes(view, input);
    }
}

static void transfer(int shared, int fail, OpalTransferError *snapshot) {
    OpalBytes *plain = opal_work_bytes_new(sizeof(sample));
    memcpy(plain->data, sample, sizeof(sample));
    OpalBytes *input = shared ? opal_std_share_bytes(plain) : plain;
    if (shared) opal_rc_dec(plain);
    assert(check_view(input, 0));
    owner_view = input;
    owner_data = input->data;
    shared_backing = opal_shared_backing(input);
    assert(!!shared_backing == shared);

    unsigned retains = worker_retains, drops = worker_drops;
    OpalAsyncTask *job = opal_std_work_new(check_import, 2, 0, OPAL_WORK_CHECKED);
    opal_std_work_capture_bytes(job, 0, input);
    opal_std_work_capture_word(job, 1, fail);
    opal_async_run(job);
    /* The pool joins before returning, making these worker observations safe. */
    assert(worker_retains - retains == (unsigned)!fail);
    assert(worker_drops - drops == (unsigned)(fail ? 1 : 2));
    OpalAsyncVoidResult result = *(OpalAsyncVoidResult *)opal_async_take(job);
    opal_async_release(job);
    if (fail) {
        assert(result.error && opal_error_is_source(result.error, "WorkerBytesError", "RejectedBytes"));
        const OpalErrorMeta *meta = opal_error_find_meta(result.error);
        assert(meta && meta->suppressed_count == 1 && !strcmp(meta->suppressed[0], "WorkerCleanup"));
        assert(opal_transfer_error_export(snapshot, result.error));
        opal_string_release((char *)result.error);
    } else {
        OpalBytes *returned = result.value;
        assert(!result.error && returned && returned != owner_view && check_view(returned, 0));
        check_sample(returned);
        assert(opal_shared_backing(returned) == shared_backing);
        assert((returned->data == owner_data) == shared);
        opal_rc_dec(returned);
    }
    check_sample(input);
    assert(opal_shared_charge() == (shared ? (int64_t)sizeof(sample) : 0));
    opal_rc_dec(input);
    owner_view = NULL;
    owner_data = NULL;
    shared_backing = NULL;
    for (size_t i = 0; i < sizeof(live_views) / sizeof(*live_views); ++i) assert(!live_views[i].view);
    assert(!opal_runtime_live_heap_bytes() && !opal_shared_charge());
}

int main(void) {
    OpalTransferError copied = {0}, shared = {0};
    transfer(0, 0, NULL);
    transfer(1, 0, NULL);
    transfer(0, 1, &copied);
    transfer(1, 1, &shared);
    assert(copied.length && copied.length == shared.length && !memcmp(copied.bytes, shared.bytes, copied.length));
    opal_transfer_error_drop(&copied);
    opal_transfer_error_drop(&shared);
    puts("Bytes copies and shared backing preserve values and checked errors with domain-local RC");
    return 0;
}
