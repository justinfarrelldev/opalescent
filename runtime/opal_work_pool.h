/* One bounded shared ready queue per executor class. Only detached raw
 * packets enter it: never a scheduler task, continuation or local handle.
 * A worker claims a job under the lock and keeps it through domain cleanup. */
#ifndef OPAL_WORK_POOL_H
#define OPAL_WORK_POOL_H
#include "opal_async_worker.h"
#if OPAL_WINDOWS
typedef volatile LONG OpalWorkStop;
#define OPAL_WORK_STOP_INIT(flag) (*(flag) = 0)
#define OPAL_WORK_STOP_SET(flag) InterlockedExchange(flag, 1)
#define OPAL_WORK_STOP_GET(flag) InterlockedCompareExchange(flag, 0, 0)
typedef volatile LONG64 OpalWorkDeadline;
#define OPAL_WORK_DEADLINE_INIT(deadline, value) (*(deadline) = (value))
#define OPAL_WORK_DEADLINE_SET(deadline, value) InterlockedExchange64(deadline, value)
#define OPAL_WORK_DEADLINE_GET(deadline) InterlockedCompareExchange64(deadline, 0, 0)
#else
#include <stdatomic.h>
typedef atomic_int OpalWorkStop;
#define OPAL_WORK_STOP_INIT(flag) atomic_init(flag, 0)
#define OPAL_WORK_STOP_SET(flag) atomic_store_explicit(flag, 1, memory_order_release)
#define OPAL_WORK_STOP_GET(flag) atomic_load_explicit(flag, memory_order_acquire)
typedef _Atomic int64_t OpalWorkDeadline;
#define OPAL_WORK_DEADLINE_INIT(deadline, value) atomic_init(deadline, value)
#define OPAL_WORK_DEADLINE_SET(deadline, value) atomic_store_explicit(deadline, value, memory_order_release)
#define OPAL_WORK_DEADLINE_GET(deadline) atomic_load_explicit(deadline, memory_order_acquire)
#endif

/* Detached from the group frames. The owner publishes an absolute grace
 * deadline once; an unarmed grace is zero. The outer links never change
 * after publication, and the groups join their workers before freeing them. */
typedef struct OpalWorkGrace {
    struct OpalWorkGrace *outer;
    _Alignas(8) OpalWorkDeadline expires_at;
} OpalWorkGrace;

enum { OPAL_WORK_WIDTH = 2, OPAL_WORK_BACKLOG = 4 };
typedef struct OpalWorkPool OpalWorkPool;
typedef struct OpalWork OpalWork;
struct OpalWork {
    void (*invoke)(OpalWork *);
    OpalWorkPool *pool;
    OpalWork *previous, *next;
    enum { OPAL_WORK_NEW, OPAL_WORK_QUEUED, OPAL_WORK_RUNNING, OPAL_WORK_DONE } state;
    OpalWorkStop stop;
    int64_t expires_at; /* Immutable enclosing timeout, if any. */
    OpalWorkGrace *grace; /* Raw deadline chain, never a scheduler pointer. */
};
struct OpalWorkPool {
    /* The first worker's mutex and condition protect the whole queue.
     * Its synchronization objects outlive every other worker. */
    OpalWorker workers[OPAL_WORK_WIDTH];
    OpalWork *first, *last;
    unsigned queued, running, width;
    int closing;
};

static OPAL_THREAD_LOCAL OpalWork *opal_active_work;
static int opal_work_stopping(void) {
    OpalWork *work = opal_active_work;
    if (!work) return 0;
    if (OPAL_WORK_STOP_GET(&work->stop)) return 1;
    int64_t expires_at = work->expires_at;
    for (OpalWorkGrace *grace = work->grace; grace; grace = grace->outer) {
        int64_t deadline = OPAL_WORK_DEADLINE_GET(&grace->expires_at);
        if (deadline && (!expires_at || deadline < expires_at)) expires_at = deadline;
    }
    if (!expires_at) return 0;
    int64_t now;
    if (opal_monotonic_time_ms(&now)) abort();
    return now >= expires_at;
}

static void opal_pool_remove(OpalWorkPool *pool, OpalWork *work) {
    if (work->state != OPAL_WORK_QUEUED || !pool->queued) abort();
    if (work->previous) work->previous->next = work->next;
    else pool->first = work->next;
    if (work->next) work->next->previous = work->previous;
    else pool->last = work->previous;
    work->previous = work->next = NULL;
    --pool->queued;
}

static OPAL_WORKER_ENTRY opal_pool_worker(void *data) {
    OpalWorkPool *pool = data;
    OpalWorker *gate = &pool->workers[0];
    opal_worker_lock(gate);
    for (;;) {
        while (!pool->first && !pool->closing) opal_worker_wait(gate, -1);
        if (pool->closing) break;
        OpalWork *work = pool->first;
        opal_pool_remove(pool, work);
        work->state = OPAL_WORK_RUNNING;
        ++pool->running;
        opal_worker_unlock(gate);

        opal_active_work = work;
        work->invoke(work);
        opal_rc_release_domain_roots();
        opal_active_work = NULL;
        if (opal_runtime_live_heap_bytes()) abort();

        opal_worker_lock(gate);
        --pool->running;
        work->state = OPAL_WORK_DONE;
        /* No access to work after publication: its owner may free it. */
    }
    opal_worker_signal(gate); /* pass shutdown to the next idle worker */
    opal_worker_unlock(gate);
    return 0;
}

/* Only the scheduler thread starts and retires the pool. A full queue
 * leaves the packet wholly with the caller for asynchronous admission. */
static int opal_pool_submit(OpalWorkPool *pool, OpalWork *work) {
    if (work->state != OPAL_WORK_NEW || !work->invoke || pool->closing) abort();
    if (!pool->width) {
        while (pool->width < OPAL_WORK_WIDTH &&
               opal_worker_try_start(&pool->workers[pool->width], opal_pool_worker, pool))
            ++pool->width;
        if (!pool->width) return -1;
    }
    OpalWorker *gate = &pool->workers[0];
    opal_worker_lock(gate);
    if (pool->queued == OPAL_WORK_BACKLOG) {
        opal_worker_unlock(gate);
        return 0;
    }
    OPAL_WORK_STOP_INIT(&work->stop);
    work->pool = pool;
    work->state = OPAL_WORK_QUEUED;
    work->previous = pool->last;
    if (pool->last) pool->last->next = work;
    else pool->first = work;
    pool->last = work;
    ++pool->queued;
    opal_worker_signal(gate);
    opal_worker_unlock(gate);
    return 1;
}

/* Queue removal and worker claim are mutually exclusive. Running native
 * work may ignore the stop bit, but retains its entire packet until done. */
static int opal_pool_poll(OpalWork *work, int stop) {
    OpalWorkPool *pool = work->pool;
    OpalWorker *gate = &pool->workers[0];
    opal_worker_lock(gate);
    if (stop) {
        OPAL_WORK_STOP_SET(&work->stop);
        if (work->state == OPAL_WORK_QUEUED) {
            opal_pool_remove(pool, work);
            work->state = OPAL_WORK_DONE;
        }
    }
    int done = work->state == OPAL_WORK_DONE;
    opal_worker_unlock(gate);
    return done;
}

static void opal_pool_close(OpalWorkPool *pool) {
    if (!pool->width) return;
    OpalWorker *gate = &pool->workers[0];
    opal_worker_lock(gate);
    if (pool->running || pool->queued || pool->first || pool->last) abort();
    pool->closing = 1;
    opal_worker_signal(gate);
    opal_worker_unlock(gate);
    while (pool->width) opal_worker_join(&pool->workers[--pool->width]);
    pool->closing = 0;
}
#endif
