/* Executor-local readiness. The OS receives only descriptor numbers and
 * masks, not pointers into application frames. No callbacks run during poll. */
#ifndef OPAL_ASYNC_READINESS_H
#define OPAL_ASYNC_READINESS_H
#include <stdbool.h>

#if !OPAL_WINDOWS
#include <poll.h>

enum { OPAL_IO_LIMIT = 256, OPAL_IO_BATCH = 32 };
typedef struct OpalIoSet {
    /* The optional child stop endpoint has no task registration. */
    struct pollfd descriptors[OPAL_IO_LIMIT + 1];
    OpalAsyncTicket tickets[OPAL_IO_LIMIT];
    size_t count;
} OpalIoSet;

/* This prefix belongs to the operation until its last resume. A readiness
 * notification is only permission to try again, never a committed read. */
typedef struct {
    short events;
    const char *error;
} OpalIoWait;

static int opal_io_pending(const OpalAsyncQueue *q) {
    return q->io && q->io->count;
}

static void opal_io_wake(OpalAsyncQueue *q, size_t index, OpalAsyncDecision decision) {
    OpalIoSet *set = q->io;
    OpalAsyncTicket ticket = set->tickets[index];
    if (!opal_async_decide(q, ticket, decision)) abort();
    short events = set->descriptors[index].revents;
    /* Keep admission order. A woken task re-arms at the tail; a continuously
     * readable descriptor cannot monopolize a bounded notification batch. */
    size_t tail = --set->count - index;
    if (tail) {
        memmove(set->descriptors + index, set->descriptors + index + 1,
                tail * sizeof(set->descriptors[0]));
        memmove(set->tickets + index, set->tickets + index + 1,
                tail * sizeof(set->tickets[0]));
    }
    OpalAsyncTask *task = opal_async_drain_ticket(q, ticket);
    if (!task) abort();
    OpalIoWait *wait = opal_async_frame(task);
    wait->events = decision == OPAL_EVENT_COMPLETED ? events : 0;
    opal_async_schedule(q, task);
}

static void opal_io_cancel(OpalAsyncQueue *q, OpalAsyncTask *task) {
    for (size_t i = 0; i < q->io->count; ++i) {
        if (q->io->tickets[i].generation == task->registration.generation) {
            opal_io_wake(q, i, OPAL_EVENT_CANCELLED);
            return;
        }
    }
    abort();
}

/* A rejected registration leaves the operation running. Its adapter must
 * retire its owned buffers and publish the checked error on this turn. */
static inline int32_t opal_io_wait(OpalIoWait *wait, int fd, short events) {
    OpalAsyncQueue *q = opal_running_queue;
    OpalAsyncTask *task = opal_current_task;
    if (!q || !task || opal_async_frame(task) != wait || fd < 0) abort();
    wait->events = 0;
    if (q->virtual_time) wait->error = "TcpUnavailableError";
    else if (!q->io && !(q->io = calloc(1, sizeof(*q->io)))) wait->error = "AllocationFailureError";
    else if (q->io->count == OPAL_IO_LIMIT) wait->error = "TcpCapacityError";
    if (wait->error) return OPAL_ASYNC_DONE;
    size_t i = q->io->count++;
    q->io->descriptors[i] = (struct pollfd){fd, events, 0};
    q->io->tickets[i] = opal_async_arm(q, task);
    task->cancel_wait = opal_io_cancel;
    return OPAL_ASYNC_IO_WAIT;
}

/* True only when the stop walk may have changed the timer heap. */
static bool opal_io_poll(OpalAsyncQueue *q, int64_t milliseconds) {
    OpalIoSet *set = q->io;
    size_t count = set ? set->count : 0;
    struct pollfd *descriptors = count ? set->descriptors : NULL;
    size_t watched = count;
#if defined(OPAL_PROCESS_DOMAINS) && OPAL_ISOLATED_POSIX
    struct pollfd stop_only;
    int stop = opal_async_process_stop_fd(q);
    if (stop >= 0) {
        /* The stop source interrupts a real wait but never keeps an
         * otherwise quiescent scheduler alive. */
        if (!count && milliseconds < 0 && !opal_output_pending(q)) return false;
        if (!count) descriptors = &stop_only;
        descriptors[watched++] = (struct pollfd){stop, POLLIN, 0};
    }
#endif
    if (!watched) return false;
    /* Console completion uses its own condition variable. Never wait on
     * either source indefinitely when the other can wake the executor. */
    if (opal_output_pending(q) && (milliseconds < 0 || milliseconds > 5)) milliseconds = 5;
    int timeout = milliseconds > INT_MAX ? INT_MAX : (int)milliseconds;
    int ready = poll(descriptors, (nfds_t)watched, timeout);
    if (ready < 0) {
        if (errno == EINTR) return false;
        if (!count) abort();
    }
#if defined(OPAL_PROCESS_DOMAINS) && OPAL_ISOLATED_POSIX
    /* The child no longer reads requests here: data, EOF, or an endpoint
     * error all request stop. The stop walk may remove other registrations,
     * so do not dispatch their old readiness observations afterward. */
    if (ready > 0 && stop >= 0 && descriptors[count].revents) {
        opal_async_latch_process_stop(q, q->diagnostic_root);
        return true;
    }
#endif
    if (!count) return false;
    size_t batch = OPAL_IO_BATCH;
    for (size_t i = 0; i < set->count && ready && batch;) {
        if (ready < 0) {
            set->descriptors[i].revents = POLLERR;
        } else if (!set->descriptors[i].revents) {
            ++i;
            continue;
        } else --ready;
        opal_io_wake(q, i, OPAL_EVENT_COMPLETED);
        --batch;
    }
    return false;
}
#else
#define opal_io_pending(q) 0
#define opal_io_poll(q, milliseconds) false
#endif
#endif
