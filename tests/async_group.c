/* The lexical owner starts a heterogeneous group. Submission is a cold
 * operation, not detached execution; capacity remains charged through cleanup. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_portability.h"

/* A scheduler checkpoint must not decide two competing deadlines from
 * different instants. Outside this single probe use the host clock. */
static int probe_clock, clock_samples;
static int service_clock(int64_t *now) {
    if (!probe_clock) return opal_monotonic_time_ms(now);
    *now = clock_samples++ ? 11 : 4;
    return 0;
}
#define opal_monotonic_time_ms service_clock
#include "async_scheduler_fixture.h"
#undef opal_monotonic_time_ms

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
static OpalAsyncTask *nested_group;
static int nested_limit, observed;
static int32_t nested(void *data) {
    OpalAsyncTask **pending = data;
    if (!*pending) {
        *pending = opal_std_group_submit(nested_group, work(), dispose);
        opal_async_wait(data, *pending);
        return OPAL_ASYNC_WAIT;
    }
    OpalAsyncVoidResult *packet = opal_async_take(*pending);
    if (nested_limit == 1) assert(packet->error && !strcmp(packet->error, "TaskGroupReentryError"));
    else assert(!packet->error);
    ++observed;
    opal_async_release(*pending);
    return OPAL_ASYNC_DONE;
}
static int32_t reenter(void *data) {
    Parent *parent = data;
    if (!parent->request) {
        nested_group = opal_std_group_open(nested_limit);
        OpalAsyncTask *job = opal_async_new(sizeof(OpalAsyncTask *), nested);
        return wait_for(parent, opal_std_group_submit(nested_group, job, dispose));
    }
    if (!observed) {
        assert(++parent->admitted < 12 && "nested admission stalled");
        return OPAL_ASYNC_YIELD;
    }
    OpalAsyncVoidResult *packet = opal_async_take(parent->request);
    assert(!packet->error);
    opal_async_release(parent->request);
    if (!parent->phase++) return wait_for(parent, opal_std_group_close(nested_group, 0));
    return OPAL_ASYNC_DONE;
}
/* Both children queue a descendant before the next manager turn. Two
 * permits remain, so the second request need not wait behind a busy job. */
static int32_t simultaneous(void *data) {
    Parent *parent = data;
    if (!parent->phase) {
        nested_group = opal_std_group_open(4);
        parent->request = opal_std_group_submit(nested_group,
            opal_async_new(sizeof(OpalAsyncTask *), nested), dispose);
        parent->late = opal_std_group_submit(nested_group,
            opal_async_new(sizeof(OpalAsyncTask *), nested), dispose);
        opal_async_start(parent->request);
        opal_async_start(parent->late);
        ++parent->phase;
        return wait_for(parent, parent->request);
    }
    if (parent->phase == 2 && observed != 2) {
        assert(++parent->admitted < 16 && "parallel submissions stalled");
        return OPAL_ASYNC_YIELD;
    }
    assert(!((OpalAsyncVoidResult *)opal_async_take(parent->request))->error);
    opal_async_release(parent->request);
    if (parent->phase++ == 1) return wait_for(parent, parent->late);
    if (parent->phase == 3) {
        assert(observed == 2);
        return wait_for(parent, opal_std_group_close(nested_group, 0));
    }
    return OPAL_ASYNC_DONE;
}
#include "async_group_service.h"
int main(void) {
    simultaneous_deadlines();
    OpalAsyncTask *root = opal_async_new(sizeof(Parent), service_parent);
    opal_async_run_virtual(root);
    opal_async_release(root);
    assert(cleaned == 2);
    root = opal_async_new(sizeof(Parent), drive);
    opal_async_run_virtual(root);
    opal_async_release(root);
    assert(made == 1003 && done == 1000 && discarded == 3);
    for (nested_limit = 1; nested_limit <= 2; ++nested_limit) {
        observed = 0;
        root = opal_async_new(sizeof(Parent), reenter);
        opal_async_run_virtual(root);
        opal_async_release(root);
        assert(observed == 1);
    }
    assert(made == 1005 && done == 1001 && discarded == 4);
    nested_limit = 4;
    observed = 0;
    root = opal_async_new(sizeof(Parent), simultaneous);
    opal_async_run_virtual(root);
    opal_async_release(root);
    assert(made == 1007 && done == 1003 && discarded == 4);
    return 0;
}
