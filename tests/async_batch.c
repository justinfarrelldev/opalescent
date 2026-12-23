/* A batch owns each child until observation, including after unlinking. */
#define _GNU_SOURCE
#include <assert.h>
#include <string.h>
#include "../runtime/opal_async.c"

static unsigned dropped, disposed, failures;

/* Short successes do not contain the trailing error slot. Void successes
 * have no packet at all. A failed packet does not own its success bytes. */
static int32_t short_success(void *data) {
    *(unsigned char *)data = 7;
    opal_async_publish(data, data);
    return OPAL_ASYNC_DONE;
}
static void take_mixed(void) {
    struct { unsigned char value; const char *error; } result = {0};
    OpalAsyncTask *tiny = opal_async_new(1, short_success);
    opal_async_run_virtual(tiny);
    opal_async_settled_take(tiny, &result, 1, offsetof(OpalAsyncVoidResult, error), 0);
    assert(result.value == 7 && !result.error);
    OpalAsyncTask *empty = opal_async_yield_now();
    opal_async_run_virtual(empty);
    OpalAsyncVoidResult out = {0};
    opal_async_settled_take(empty, &out, 0, offsetof(OpalAsyncVoidResult, error), 0);
    assert(!out.value && !out.error);
    OpalAsyncTask *failed = opal_async_sleep_ms(-1);
    failed->batch_fallible = 1;
    opal_async_run_virtual(failed);
    opal_async_settled_take(failed, &out, 0, offsetof(OpalAsyncVoidResult, error), 0);
    assert(!strcmp(out.error, "InvalidDurationError"));
}
static void prefix(void *data) { (void)data; ++dropped; }
static void dispose(void *packet) {
    const char *error = ((OpalAsyncVoidResult *)packet)->error;
    if (error) {
        assert(!strcmp(error, "InvalidDurationError"));
        ++failures;
    }
    ++disposed;
}
static OpalAsyncTask *batch(void) {
    OpalAsyncTask *job = opal_async_all_settled(3);
    opal_async_batch_push(job, opal_async_sleep_ms(500), dispose, 1);
    opal_async_batch_push(job, opal_async_sleep_ms(-1), dispose, 1);
    opal_async_batch_push(job, opal_async_sleep_ms(100), dispose, 1);
    return job;
}

typedef struct { int pc, cancel; OpalAsyncTask *job; } Observer;
static int32_t observe(void *frame) {
    Observer *body = frame;
    if (!body->pc++) {
        body->job = batch();
        opal_async_start(body->job);
        return OPAL_ASYNC_YIELD;
    }
    if (body->pc == 2) return OPAL_ASYNC_YIELD;
    if (body->pc == 3) {
        assert(opal_running_queue->timer_count == 2);
        if (body->cancel) opal_async_request_stop(body->job);
        opal_async_wait(frame, body->job);
        return OPAL_ASYNC_WAIT;
    }
    assert(!opal_running_queue->timer_count);
    if (body->cancel) {
        assert(body->job->cancelled && !body->job->result);
        assert(disposed == 1 && failures == 1);
    } else {
        assert(opal_running_queue->virtual_ms == 500);
        OpalSettled *items = *(OpalSettled **)opal_async_take(body->job);
        opal_async_release(body->job);
        OpalAsyncTask *first = opal_async_settled_next(items);
        assert(((OpalAsyncTimer *)opal_async_frame(first))->duration == 500);
        assert(!((OpalAsyncVoidResult *)opal_async_take(first))->error);
        opal_async_release(first);
        assert(!disposed);
        opal_async_settled_drop(items);
        assert(disposed == 2 && failures == 1);
        return OPAL_ASYNC_DONE;
    }
    opal_async_release(body->job);
    return OPAL_ASYNC_DONE;
}
static int32_t fail(void *data) {
    opal_async_publish_abort(data, 17);
    return OPAL_ASYNC_DONE;
}
static void abort_behind_timer(void) {
    OpalAsyncTask *job = opal_async_all_settled(2);
    opal_async_batch_push(job, opal_async_sleep_ms(60000), dispose, 1);
    opal_async_batch_push(job, opal_async_new(1, fail), dispose, 0);
    opal_async_run_virtual(job);
    assert(job->test_failure == 17 && !job->result && !job->cancelled);
    assert(!disposed); /* Stop the first member before its timer fires. */
    opal_async_release(job);
}
static void decide_batch(int mode, int first, int second, int winner, unsigned losers) {
    disposed = failures = 0;
    OpalAsyncTask *group = opal_std_async_choose(2, mode, 0, offsetof(OpalAsyncVoidResult, error), 1, 0);
    opal_async_batch_push(group, opal_async_sleep_ms(first), dispose, 1);
    opal_async_batch_push(group, opal_async_sleep_ms(second), dispose, 1);
    opal_async_run_virtual(group);
    OpalBatch *state = opal_async_frame(group);
    assert(!state->items && state->winner == (size_t)winner);
    assert(!group->first_child && !group->cancelled && !group->test_failure);
    const OpalAsyncVoidResult *result = opal_async_take(group);
    if ((winner == 1 ? first : second) < 0) {
        assert(result->error && !strcmp(result->error, "InvalidDurationError"));
    } else assert(!result->error);
    /* Equal timers can both commit before either continuation executes.
     * The second success must still retire through its original visitor. */
    assert(disposed == losers && failures == (first == second && first >= 0 ? 0 : losers));
    opal_async_release(group);
}

static void unknown_empty(int mode) {
    /* A runtime-sized choice has a checked error lane even when all of its
     * possible members are infallible. Exercise nontrivial packet padding. */
    struct Result { uint64_t values[3]; const char *error; };
    OpalAsyncTask *group = opal_std_async_choose(0, mode, 24, offsetof(struct Result, error), 1, 0);
    assert(!group->result && group->state == OPAL_COLD);
    opal_async_run_virtual(group);
    const struct Result *result = opal_async_take(group);
    assert(result && result->error && !strcmp(result->error, "EmptyBatchError"));
    assert(!group->first_child && !group->cancelled && !group->test_failure);
    assert(!((OpalBatch *)opal_async_frame(group))->items);
    opal_async_release(group);
}

static void decisions(void) {
    unknown_empty(OPAL_BATCH_RACE);
    unknown_empty(OPAL_BATCH_FIRST_SUCCESS);
    /* A later completion interrupts a parked first member. Equal-time
     * timers enter the owner decision in stable admission order. */
    decide_batch(OPAL_BATCH_RACE, 60000, 1, 2, 0);
    /* With one promotion per turn, the second equal-time timer can still
     * be parked when cancelled; it then has no success share to retire. */
    decide_batch(OPAL_BATCH_RACE, 5, 5, 1, opal_async_setting("OPAL_ASYNC_TIMER_BATCH", OPAL_TIMER_BATCH, 4096) == 1 ? 0 : 1);
    decide_batch(OPAL_BATCH_RACE, 60000, -1, 2, 0);
    decide_batch(OPAL_BATCH_FIRST_SUCCESS, -1, 1, 2, 1);
    decide_batch(OPAL_BATCH_FIRST_SUCCESS, -1, -1, 1, 1);
    decide_batch(OPAL_BATCH_ALL, 60000, -1, 2, 0);
    OpalAsyncTask *group = opal_std_async_choose(2, OPAL_BATCH_RACE, 1, offsetof(OpalAsyncVoidResult, error), 1, 0);
    opal_async_batch_push(group, opal_async_new(1, short_success), dispose, 0);
    opal_async_batch_push(group, opal_async_sleep_ms(-1), dispose, 1);
    opal_async_run_virtual(group);
    const unsigned char *bytes = opal_async_take(group);
    assert(*bytes == 7 && !((const OpalAsyncVoidResult *)bytes)->error);
    opal_async_release(group);
    group = opal_std_async_choose(0, OPAL_BATCH_ALL, 0, 0, 0, 0);
    opal_async_run_virtual(group);
    assert(!group->result && !group->cancelled);
    opal_async_release(group);
    disposed = failures = 0;
}

int main(void) {
    decisions();
    take_mixed();
    abort_behind_timer();
    OpalAsyncTask *cold = opal_async_all_settled(3);
    for (int i = 0; i < 2; ++i) {
        OpalAsyncTask *child = opal_async_yield_now();
        opal_async_set_cold_drop(child, prefix);
        opal_async_batch_push(cold, child, dispose, 0);
    }
    opal_async_drop_cold(cold);
    assert(dropped == 2 && !disposed);
    OpalAsyncTask *empty = opal_async_all_settled(0);
    opal_async_run_virtual(empty);
    OpalSettled *items = *(OpalSettled **)opal_async_take(empty);
    assert(!opal_async_settled_next(items));
    opal_async_settled_drop(items);
    opal_async_release(empty);
    for (int cancel = 0; cancel < 2; ++cancel) {
        disposed = failures = 0;
        OpalAsyncTask *root = opal_async_new(sizeof(Observer), observe);
        ((Observer *)opal_async_frame(root))->cancel = cancel;
        opal_async_run_virtual(root);
        opal_async_release(root);
    }
}
