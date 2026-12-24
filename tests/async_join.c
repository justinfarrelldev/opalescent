/* Exceptional local scope exit: stop everybody before joining anybody.
 * Completed packets keep their own typed disposal code through the join. */
#define _GNU_SOURCE
#include <assert.h>
#include <string.h>
#include "async_scheduler_fixture.h"

static char events[8];
static size_t used;
static void dispose(void *packet) {
    assert(used < sizeof(events) - 1);
    events[used++] = *(char *)packet;
}
static int32_t complete(void *data) {
    opal_async_publish(data, data);
    return OPAL_ASYNC_DONE;
}
static void start_value(char letter) {
    OpalAsyncTask *job = opal_async_new(1, complete);
    *(char *)opal_async_frame(job) = letter;
    opal_async_start_owned(job, dispose);
}

typedef struct { int pc; OpalAsyncTask *next; } Body;
static int32_t owner(void *data) {
    Body *body = data;
    if (!body->pc++) {
        start_value('A');
        opal_async_start_owned(opal_async_sleep_ms(80000), dispose);
        start_value('B');
        opal_async_start_owned(opal_async_sleep_ms(60000), dispose);
        return OPAL_ASYNC_YIELD;
    }
    if (body->next) opal_async_dispose(body->next);
    else assert(opal_running_queue->timer_count == 2);
    body->next = opal_async_join_next();
    assert(!opal_running_queue->timer_count);
    if (body->next) {
        opal_async_wait(data, body->next);
        return OPAL_ASYNC_WAIT;
    }
    assert(!strcmp(events, "AB"));
    assert(!opal_async_cancel_requested());
    return OPAL_ASYNC_DONE;
}
int main(void) {
    OpalAsyncTask *root = opal_async_new(sizeof(Body), owner);
    opal_async_run_virtual(root);
    assert(!root->first_child && !root->last_child && !root->cancelled);
    opal_async_release(root);
    return 0;
}
