/* Admission commits when the permit transfers, not when the submitter
 * gets its next turn. A delayed timer poll cannot authorize expired work. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

static int late, ran, dropped;
static OpalAsyncTask *group;
static void drop(void *data) { (void)data; ++dropped; }
static void dispose(void *data) { assert(!((OpalAsyncVoidResult *)data)->error); }
static int32_t occupy(void *data) {
    (void)data;
    OpalGroup *state = opal_async_frame(group);
    if (!state->first) return OPAL_ASYNC_YIELD;
    assert(state->first->work && state->first->waiting);
    opal_running_queue->virtual_ms = late ? 5 : 4;
    return OPAL_ASYNC_DONE;
}
static int32_t admitted(void *data) {
    (void)data;
    ++ran;
    opal_running_queue->virtual_ms = 9;
    return OPAL_ASYNC_DONE;
}
typedef struct { int phase; OpalAsyncTask *request; } Root;
static int32_t drive(void *data) {
    Root *root = data;
    if (root->request) {
        OpalAsyncVoidResult *out = opal_async_take(root->request);
        if (root->phase == 2) {
            assert(ran == !late && dropped == late);
            if (late) assert(out->error && !strcmp(out->error, "TimeoutError"));
            else assert(!out->error);
        } else assert(!out->error);
        opal_async_release(root->request);
    }
    if (++root->phase == 1) {
        group = opal_std_group_open(1);
        root->request = opal_std_group_submit(group, opal_async_new(1, occupy), dispose);
    } else if (root->phase == 2) {
        OpalAsyncTask *item = opal_async_new(1, admitted);
        opal_async_set_cold_drop(item, drop);
        OpalAsyncTask *submit = opal_std_group_submit(group, item, dispose);
        root->request = opal_async_timeout(submit, 5, sizeof(void *), offsetof(OpalAsyncVoidResult, error), 1, dispose);
    } else if (root->phase == 3) root->request = opal_std_group_close(group, 0);
    else return OPAL_ASYNC_DONE;
    opal_async_wait(data, root->request);
    return OPAL_ASYNC_WAIT;
}
int main(void) {
    for (late = 1; late >= 0; --late) {
        ran = dropped = 0;
        OpalAsyncTask *root = opal_async_new(sizeof(Root), drive);
        opal_async_run_virtual(root);
        opal_async_release(root);
    }
    return 0;
}
