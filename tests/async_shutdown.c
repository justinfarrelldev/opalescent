#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

#if !OPAL_WINDOWS
static volatile sig_atomic_t host_signal;
static int requested;
static void host(int number) { host_signal = number; }

static int32_t interrupt_waiters(void *frame) {
    (void)frame;
    assert(opal_running_queue->timer_count == 2);
    assert(opal_shutdown_subscribers == 1 && !opal_shutdown_requested());
    assert(raise(requested) == 0);
    assert(raise(requested) == 0);
    assert(!host_signal && opal_shutdown_requested());
    return OPAL_ASYNC_DONE;
}

static void exercise(int number) {
    requested = number;
    host_signal = 0;
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *first = opal_async_wait_for_shutdown();
    OpalAsyncTask *second = opal_async_wait_for_shutdown();
    OpalAsyncTask *sender = opal_async_new(1, interrupt_waiters);
    assert(!opal_shutdown_subscribers);
    opal_async_schedule(&queue, first);
    opal_async_schedule(&queue, second);
    opal_async_schedule(&queue, sender);
    opal_async_drain(&queue);
    assert(!queue.registrations.live && !queue.timer_count);
    assert(first->state == OPAL_COMPLETE && !first->cancelled);
    assert(second->state == OPAL_COMPLETE && !second->cancelled);
    opal_async_release(first);
    opal_async_release(second);
    opal_async_release(sender);
    opal_shutdown_release(&queue);
    assert(!opal_shutdown_subscribers);
    assert(raise(number) == 0 && host_signal == number);
}
#endif

int main(void) {
#if !OPAL_WINDOWS
    struct sigaction action = {0};
    action.sa_handler = host;
    assert(!sigemptyset(&action.sa_mask));
    assert(!sigaction(SIGINT, &action, NULL));
    assert(!sigaction(SIGTERM, &action, NULL));
    exercise(SIGINT);
    exercise(SIGTERM);
#endif
    return 0;
}
