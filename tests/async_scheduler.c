/* Independent scheduler ABI test. Compile as C11 with assertions enabled. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

typedef struct {
    int turns;
    int id;
} TestFrame;

static int trace[6];
static int next;

static int32_t step(void *data) {
    TestFrame *frame = data;
    trace[next++] = frame->id;
    return ++frame->turns < 3 ? OPAL_ASYNC_YIELD : OPAL_ASYNC_DONE;
}

typedef struct {
    int phase;
    OpalAsyncTask *child;
} Parent;

static int32_t join_child(void *data) {
    Parent *parent = data;
    if (parent->phase++ == 0) {
        parent->child = opal_async_new(sizeof(TestFrame), step);
        opal_async_wait(data, parent->child);
        assert(next == 0);
        return OPAL_ASYNC_WAIT;
    }
    assert(parent->phase == 2 && next == 3);
    opal_async_release(parent->child);
    return OPAL_ASYNC_DONE;
}

int main(void) {
    OpalAsyncQueue queue = {0};
    OpalAsyncTask *named = opal_async_yield_now();
    opal_async_schedule(&queue, named);
    opal_async_request_stop(named);
    opal_async_drain(&queue);
    assert(opal_async_child_cancelled(named) && !named->result);
    opal_async_release(named);
    OpalAsyncTask *left = opal_async_new(sizeof(TestFrame), step);
    OpalAsyncTask *right = opal_async_new(sizeof(TestFrame), step);
    TestFrame *a = opal_async_frame(left);
    TestFrame *b = opal_async_frame(right);
    a->id = 1;
    b->id = 2;
    opal_async_schedule(&queue, left);
    opal_async_schedule(&queue, right);
    assert(next == 0);
    opal_async_drain(&queue);
    assert(next == 6 && a->turns == 3 && b->turns == 3);
    for (int i = 0; i < next; ++i) assert(trace[i] == 1 + i % 2);
    opal_async_release(left);
    opal_async_release(right);
    OpalAsyncTask *root = opal_async_new(sizeof(TestFrame), step);
    next = 0;
    opal_async_run(root);
    assert(next == 3);
    opal_async_release(root);
    next = 0;
    root = opal_async_new(sizeof(Parent), join_child);
    opal_async_run(root);
    assert(((Parent *)opal_async_frame(root))->phase == 2);
    opal_async_release(root);
    return 0;
}
