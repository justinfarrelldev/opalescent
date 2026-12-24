/* A pending submit can own the last capability needed by a sibling's
 * cleanup. Reject it before joining, then surface the decision exactly once. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static int rejected, joined, turns;
static OpalAsyncTask *group;
static void reject(void *data) { (void)data; assert(++rejected == 1); }
static void dispose(void *data) { (void)data; abort(); }
static int32_t never(void *data) { (void)data; abort(); }
static int32_t sibling(void *data) {
    (void)data;
    assert(++turns < 40 && "join stalled on a pending submission");
    if (!opal_async_loop_stop() || !rejected) return OPAL_ASYNC_YIELD;
    ++joined;
    opal_async_suppress("CleanupError");
    return OPAL_ASYNC_CANCELLED;
}
static int32_t fail(void *data) {
    OpalGroup *state = opal_async_frame(group);
    if (!state->first) return OPAL_ASYNC_YIELD;
    assert(state->first->work && !rejected && state->jobs.reserved == 2);
    OpalAsyncVoidResult *packet = data;
    packet->error = "PrimaryError";
    opal_async_publish(data, packet);
    return OPAL_ASYNC_DONE;
}
typedef struct { OpalAsyncTask *pending; int phase; } Root;
static int32_t drive(void *data) {
    Root *root = data;
    if (!root->phase) group = opal_std_group_open(2);
    else {
        OpalAsyncVoidResult *result = opal_async_take(root->pending);
        if (root->phase == 3) {
            assert(joined == 1 && rejected == 1);
            assert(result->error && !strcmp(result->error, "PrimaryError"));
            assert(group->suppressed && group->suppressed->count == 1);
            assert(!strcmp(group->suppressed->names[0], "CleanupError"));
        } else assert(!result->error);
        opal_async_release(root->pending);
    }
    OpalAsyncTask *job;
    switch (++root->phase) {
        case 1: job = opal_async_new(1, sibling); break;
        case 2: job = opal_async_new(sizeof(OpalAsyncVoidResult), fail); break;
        case 3: job = opal_async_new(1, never); opal_async_set_cold_drop(job, reject); break;
        case 4: root->pending = opal_std_group_finish(group); job = NULL; break;
        case 5: root->pending = opal_std_group_close(group, 0); job = NULL; break;
        default: return OPAL_ASYNC_DONE;
    }
    if (job) root->pending = opal_std_group_submit(group, job, dispose);
    opal_async_wait(data, root->pending);
    return OPAL_ASYNC_WAIT;
}
int main(void) {
    OpalAsyncTask *root = opal_async_new(sizeof(Root), drive);
    opal_async_run_virtual(root);
    opal_async_release(root);
    assert(rejected == 1 && joined == 1);
    return 0;
}
