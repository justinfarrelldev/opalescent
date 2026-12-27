/* Distinguish inline execution, yielding in start, and serial await by
 * observing events in owner memory, never by relative output timing. */
#define _GNU_SOURCE
#include <assert.h>
#include <string.h>
#include "async_scheduler_fixture.h"

static char events[16];
static size_t count;
static void trace(char event) {
    assert(count + 1 < sizeof(events));
    events[count++] = event;
}

typedef struct { int stage; char id; } Work;
static int32_t step(void *data) {
    Work *work = data;
    if (!work->stage++) {
        trace(work->id);
        if (work->id == 'A') return OPAL_ASYNC_YIELD;
    }
    trace(work->id == 'A' ? 'a' : 'b');
    opal_async_publish(data, &work->id);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *prepare(char id) {
    trace(id == 'A' ? '1' : '2');
    OpalAsyncTask *job = opal_async_new(sizeof(Work), step);
    ((Work *)opal_async_frame(job))->id = id;
    return job;
}

typedef struct { int pc; OpalAsyncTask *first, *second; } Owner;
static int32_t root(void *data) {
    Owner *owner = data;
    switch (owner->pc++) {
    case 0:
        owner->first = prepare('A');
        trace('P');
        opal_async_start(owner->first);
        owner->second = prepare('B');
        opal_async_start(owner->second);
        trace('S');
        opal_async_wait(data, owner->first);
        return OPAL_ASYNC_WAIT;
    case 1:
        assert(!strcmp(events, "1P2SABba"));
        trace(*(char *)opal_async_take(owner->first));
        opal_async_release(owner->first);
        opal_async_wait(data, owner->second);
        return OPAL_ASYNC_WAIT;
    default:
        trace(*(char *)opal_async_take(owner->second));
        opal_async_release(owner->second);
        return OPAL_ASYNC_DONE;
    }
}

int main(void) {
    OpalAsyncTask *owner = opal_async_new(sizeof(Owner), root);
    opal_async_run_virtual(owner);
    assert(!strcmp(events, "1P2SABbaAB"));
    opal_async_release(owner);
    return 0;
}
