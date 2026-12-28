/* A readable socket, a timer and a ready peer must all progress while a
 * producer keeps the FIFO nonempty. No wall-clock sleeps or external peers. */
#include "../runtime/opal_portability.h"
#include <assert.h>
#include <pthread.h>
#include <sched.h>
#include <sys/socket.h>
#include <unistd.h>
#include "../runtime/opal_async.c"

static OpalAsyncQueue q;
static int pair_fd[2];
static unsigned turns, peers;
static OpalAsyncTask *reader, *timer;
static int immediate;
static uint64_t ready_at;

static void check_ready_budget(void) {
    if (immediate) assert(ready_at && q.turns - ready_at <= q.ready_budget);
}

static int32_t read_step(void *frame) {
    OpalIoWait *wait = frame;
    if (opal_current_task->stop_requested) return OPAL_ASYNC_CANCELLED;
    if (!wait->events) return opal_io_wait(wait, pair_fd[0], POLLIN);
    assert(wait->events & POLLIN);
    char value;
    assert(recv(pair_fd[0], &value, 1, MSG_DONTWAIT) == 1 && value == 'Q');
    check_ready_budget();
    return OPAL_ASYNC_DONE;
}

static int32_t peer(void *frame) {
    (void)frame;
    check_ready_budget();
    ++peers;
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *instant;
static int32_t flood(void *frame) {
    if (instant) {
        OpalAsyncVoidResult *result = opal_async_take(instant);
        assert(result && !result->error);
        opal_async_release(instant);
        instant = NULL;
    }
    assert(++turns <= 8);
    if (turns == 1) {
        assert(reader->state == OPAL_WAITING);
        assert(timer->state == OPAL_WAITING && q.timer_count == 1);
        assert(write(pair_fd[1], "Q", 1) == 1);
        /* All three sources are ready now. Count dispatches, not awaits. */
        ready_at = q.turns;
    }
    if (immediate && turns <= 4) {
        instant = opal_async_sleep_ms(0);
        opal_async_wait(frame, instant);
        return OPAL_ASYNC_WAIT;
    }
    if (reader->state == OPAL_COMPLETE && timer->state == OPAL_COMPLETE && peers) return OPAL_ASYNC_DONE;
    assert(!immediate); /* No pending source when the fast-await flood ends. */
    return OPAL_ASYNC_YIELD;
}

/* Unlike sleep_ms(0), enter the timer heap even for an immediately due
 * alarm. Its second turn must come from polling, not a ready-queue yield. */
static int32_t due_alarm(void *frame) {
    OpalAsyncTimer *alarm = frame;
    if (!alarm->armed) return OPAL_ASYNC_TIMER;
    assert(turns && q.timer_count == 0);
    check_ready_budget();
    return opal_timer_step(frame);
}

static void fairness(void) {
    q = (OpalAsyncQueue){ .ready_budget = 4 };
    reader = opal_async_new(sizeof(OpalIoWait), read_step);
    timer = opal_async_new(sizeof(OpalAsyncTimer), due_alarm);
    OpalAsyncTask *busy = opal_async_new(1, flood);
    OpalAsyncTask *other = opal_async_new(1, peer);
    opal_async_schedule(&q, reader);
    opal_async_schedule(&q, timer);
    opal_async_schedule(&q, busy);
    opal_async_schedule(&q, other);
    opal_async_drain(&q);
    assert(peers == 1 && !q.io && !q.registrations.live);
    assert(opal_async_take(timer));
    opal_async_release(timer);
    opal_async_release(reader);
    opal_async_release(other);
    opal_async_release(busy);
}

static void disarm(void) {
    OpalAsyncQueue *previous = opal_running_queue;
    opal_running_queue = &q;
    OpalAsyncTask *first = opal_async_new(sizeof(OpalIoWait), read_step);
    OpalAsyncTask *second = opal_async_new(sizeof(OpalIoWait), read_step);
    opal_async_schedule(&q, first);
    opal_async_schedule(&q, second);
    opal_current_task = opal_async_take_ready(&q);
    assert(opal_async_dispatch(first) == OPAL_ASYNC_IO_WAIT);
    OpalAsyncTicket stale = first->registration;
    opal_async_request_stop(first);
    assert(first->state == OPAL_READY && !q.registrations.live);
    opal_current_task = opal_async_take_ready(&q);
    assert(opal_async_dispatch(second) == OPAL_ASYNC_IO_WAIT);
    assert(second->registration.index == stale.index && !opal_async_lookup(&q, stale));
    opal_current_task = NULL;
    assert(write(pair_fd[1], "Q", 1) == 1);
    opal_async_drain(&q);
    assert(first->cancelled && !second->cancelled && !q.io);
    opal_async_release(first);
    opal_async_release(second);
    opal_running_queue = previous;
}

static int32_t watch(void *frame) {
    OpalIoWait *wait = frame;
    if (opal_current_task->stop_requested) return OPAL_ASYNC_CANCELLED;
    return wait->events ? OPAL_ASYNC_DONE : opal_io_wait(wait, pair_fd[0], POLLOUT);
}

static void bounded(void) {
    OpalAsyncTask *tasks[OPAL_IO_LIMIT + 1];
    opal_running_queue = &q;
    for (unsigned i = 0; i <= OPAL_IO_LIMIT; ++i) {
        tasks[i] = opal_async_new(sizeof(OpalIoWait), watch);
        opal_async_schedule(&q, tasks[i]);
        opal_current_task = opal_async_take_ready(&q);
        int action = opal_async_dispatch(tasks[i]);
        if (i < OPAL_IO_LIMIT) assert(action == OPAL_ASYNC_IO_WAIT);
        else {
            OpalIoWait *wait = opal_async_frame(tasks[i]);
            assert(action == OPAL_ASYNC_DONE && !strcmp(wait->error, "TcpCapacityError"));
            assert(!tasks[i]->registration.generation);
            opal_async_complete(&q, tasks[i]);
        }
    }
    opal_current_task = NULL;
    opal_io_poll(&q, 0);
    assert(q.io->count == OPAL_IO_LIMIT - OPAL_IO_BATCH);
    assert(q.head == tasks[0] && q.tail == tasks[OPAL_IO_BATCH - 1]);
    opal_async_request_stop(tasks[OPAL_IO_BATCH + 1]);
    opal_async_drain(&q);
    assert(tasks[OPAL_IO_BATCH + 1]->cancelled && !q.io && !q.registrations.live);
    for (unsigned i = 0; i <= OPAL_IO_LIMIT; ++i) opal_async_release(tasks[i]);
    opal_running_queue = NULL;
}

/* Only the watchdog can make this descriptor readable. Publishing just
 * before dispatch would show a running task forever and hit the deadline. */
static void *observe_idle(void *data) {
    char report[OPAL_WATCHDOG_BYTES];
    for (;;) {
        if (opal_async_watchdog_read(data, report, sizeof(report)) &&
            strstr(report, "waiting for external event")) break;
        sched_yield();
    }
    assert(strstr(report, "ready=0 timers=0 registrations=1"));
    assert(strstr(report, "accept.op:12") && !strstr(report, "wait cycle"));
    assert(write(pair_fd[1], "Q", 1) == 1);
    return NULL;
}

static void idle_snapshot(void) {
    OpalAsyncWatchdog *monitor = opal_async_watchdog_new();
    assert(monitor);
    opal_async_set_watchdog(monitor);
    OpalAsyncTask *task = opal_async_new(sizeof(OpalIoWait), read_step);
    opal_std_async_creation_site(task, "accept.op:12");
    pthread_t watcher;
    assert(!pthread_create(&watcher, NULL, observe_idle, monitor));
    opal_async_run(task);
    opal_async_release(task);
    opal_async_set_watchdog(NULL);
    assert(!pthread_join(watcher, NULL));
    opal_async_watchdog_free(monitor);
    puts("watchdog: external wait published before the reader released idle poll");
}

int main(void) {
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, pair_fd) == 0);
    fairness();
    turns = peers = 0;
    immediate = 1;
    fairness();
    assert(turns == 5 && !instant);
    puts("fairness: socket, alarm and peer serviced within the ready-turn budget");
    immediate = 0;
    disarm();
    bounded();
    idle_snapshot();
    close(pair_fd[0]);
    close(pair_fd[1]);
    return 0;
}
