/* A detached raw job can migrate before it starts, never during a call.
 * Saturate both domains without clocks or scheduler polling races. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_async_worker.h"
#include "../runtime/opal_rc.c"
#include "../runtime/opal_string.c"
#include "../runtime/opal_error.c"
#include "../runtime/opal_work_pool.h"

typedef struct {
    OpalWork work;
    int hold, uninterruptible, started, release, ran, saw_stop;
    uint64_t origin;
} Probe;

static void execute(OpalWork *work) {
    Probe *probe = (Probe *)work;
    assert(!opal_runtime_live_heap_bytes() && !registered_string_count && !module_roots);
    char *root = opal_error_duplicate_text("local root");
    assert(root && opal_error_alloc_meta(root));
    opal_rc_register_module_root(root);
    assert(opal_std_root_generation == probe->origin);
    OpalWorker *gate = &work->pool->workers[0];
    opal_worker_lock(gate);
    probe->started = 1;
    ++probe->ran;
    opal_worker_unlock(gate);
    while (probe->hold) {
        opal_worker_lock(gate);
        int release = probe->release;
        opal_worker_unlock(gate);
        if (release) break;
        if (!probe->uninterruptible && opal_work_stopping()) {
            probe->saw_stop = 1;
            break;
        }
    }
    assert(opal_error_find_meta(root));
    /* The pool must release roots before this domain runs another job. */
}

static void wait_for(Probe *probe, int complete) {
    OpalWorker *gate = &probe->work.pool->workers[0];
    for (;;) {
        opal_worker_lock(gate);
        int ready = complete ? probe->work.state == OPAL_WORK_DONE : probe->started;
        opal_worker_unlock(gate);
        if (ready) return;
    }
}

static void release(Probe *probe) {
    OpalWorker *gate = &probe->work.pool->workers[0];
    opal_worker_lock(gate);
    probe->release = 1;
    opal_worker_unlock(gate);
}

int main(void) {
    OpalWorkPool cpu = {0}, blocking = {0};
    Probe busy = {.work.invoke = execute, .hold = 1, .uninterruptible = 1,
                  .origin = opal_std_root_generation};
    Probe work[OPAL_WORK_WIDTH + OPAL_WORK_BACKLOG + 1] = {0};
    assert(opal_pool_submit(&blocking, &busy.work) == 1);
    wait_for(&busy, 0);
    size_t capacity = OPAL_WORK_WIDTH + OPAL_WORK_BACKLOG;
    for (size_t i = 0; i <= capacity; ++i) {
        work[i] = (Probe){.work.invoke = execute, .hold = i < OPAL_WORK_WIDTH,
                          .origin = opal_std_root_generation};
        assert(opal_pool_submit(&cpu, &work[i].work) == (i < capacity));
        if (i < OPAL_WORK_WIDTH) wait_for(&work[i], 0);
    }
    /* Neither queued job can have started; removal returns the slot
     * immediately, even with both workers inside uninterruptible code. */
    Probe *queued = &work[OPAL_WORK_WIDTH + 1];
    assert(opal_pool_poll(&queued->work, 1) && !queued->ran);
    assert(opal_pool_submit(&cpu, &work[capacity].work));
    assert(!opal_pool_poll(&busy.work, 1));
    assert(!opal_pool_poll(&work[0].work, 1));
    wait_for(&work[capacity], 1);
    assert(work[0].ran == 1 && work[0].saw_stop);
    for (unsigned i = 1; i < OPAL_WORK_WIDTH; ++i) release(&work[i]);
    for (size_t i = 0; i <= capacity; ++i) {
        wait_for(&work[i], 1);
        assert(work[i].ran == (&work[i] != queued));
    }
    opal_pool_close(&cpu);
    assert(!opal_pool_poll(&busy.work, 0));
    release(&busy);
    wait_for(&busy, 1);
    opal_pool_close(&blocking);
    assert(busy.ran == 1 && !busy.saw_stop && !opal_work_stopping());
    /* A fresh run cannot inherit a stop, root or synchronization object. */
    Probe again = {.work.invoke = execute, .origin = opal_std_root_generation};
    assert(opal_pool_submit(&cpu, &again.work) == 1);
    wait_for(&again, 1);
    opal_pool_close(&cpu);
    assert(again.ran == 1);
    return 0;
}
