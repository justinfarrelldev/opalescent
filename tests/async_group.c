/* The lexical owner starts a heterogeneous group. Submission is a cold
 * operation, not detached execution; capacity remains charged through cleanup. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async.c"

typedef struct { int turns; OpalAsyncVoidResult packet; } Work;
static int made, active, peak, done, discarded, disposed;
static void discard(void *data) { assert(!((Work *)data)->turns); ++discarded; }
static void dispose(void *data) {
    assert(data && !((OpalAsyncVoidResult *)data)->error);
    ++disposed;
}
static int32_t step(void *data, int checked) {
    Work *job = data;
    if (!job->turns && ++active > peak) peak = active;
    assert(active <= 2);
    if (++job->turns <= 10) return OPAL_ASYNC_YIELD;
    --active;
    ++done;
    if (checked) opal_async_publish(data, &job->packet);
    return OPAL_ASYNC_DONE;
}
static int32_t handle(void *data) { return step(data, 1); }
static int32_t simple(void *data) { return step(data, 0); }
static OpalAsyncTask *work(void) {
    OpalAsyncTask *task = opal_async_new(sizeof(Work), ++made % 2 ? handle : simple);
    opal_async_set_cold_drop(task, discard);
    return task;
}
typedef struct { OpalAsyncTask *group, *request, *late; int admitted, phase; } Parent;
static int32_t wait_for(Parent *parent, OpalAsyncTask *task) {
    parent->request = task;
    opal_async_wait(parent, task);
    return OPAL_ASYNC_WAIT;
}
static int32_t drive(void *data) {
    Parent *parent = data;
    if (!parent->phase && !parent->group) {
        parent->group = opal_std_group_open(2);
        opal_async_drop_cold(opal_std_group_submit(parent->group, work(), dispose));
        assert(discarded == 1 && !active);
    }
    if (parent->request) {
        OpalAsyncTask *task = parent->request;
        assert(!task->cancelled);
        OpalAsyncVoidResult *packet = opal_async_take(task);
        if (parent->phase == 2 || parent->phase == 4) {
            assert(packet->error && !strcmp(packet->error, "TaskGroupClosedError"));
            assert(discarded == (parent->phase == 2 ? 2 : 3));
        } else assert(!packet->error);
        opal_async_release(task);
        if (parent->phase == 4) return OPAL_ASYNC_DONE;
        if (parent->phase == 3) {
            parent->group = NULL;
            ++parent->phase;
            return wait_for(parent, parent->late);
        }
        if (!parent->phase) {
            ++parent->admitted;
            assert(parent->admitted - done <= 2);
        }
    }
    if (parent->admitted < 1000)
        return wait_for(parent, opal_std_group_submit(parent->group, work(), dispose));
    if (!parent->phase++) return wait_for(parent, opal_std_group_finish(parent->group));
    assert(done == 1000 && peak == 2 && active == 0 && disposed == 500);
    if (parent->phase == 2)
        return wait_for(parent, opal_std_group_submit(parent->group, work(), dispose));
    /* Runtime defense in depth: a stale cold admission cannot dereference
     * the manager after close, even if a binding violates lexical scope. */
    parent->late = opal_std_group_submit(parent->group, work(), dispose);
    return wait_for(parent, opal_std_group_close(parent->group, 0));
}
int main(void) {
    OpalAsyncTask *root = opal_async_new(sizeof(Parent), drive);
    opal_async_run_virtual(root);
    opal_async_release(root);
    assert(made == 1003 && done == 1000 && discarded == 3);
}
