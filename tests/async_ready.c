/* Make the I/O notification ready before the pressure test. The barrier
 * belongs to test setup only; no measured turn waits on a host thread. */
#include <assert.h>
#include <unistd.h>

static OpalAsyncQueue queue;
static OpalAsyncTask *timer, *output, *instant;
static int peer_turns, observations;

static int32_t peer(void *data) {
    (void)data;
    ++peer_turns;
    return observations < 12 ? OPAL_ASYNC_YIELD : OPAL_ASYNC_DONE;
}

static int32_t flood(void *data) {
    if (instant) {
        OpalAsyncVoidResult *result = opal_async_take(instant);
        assert(!result->error);
        opal_async_release(instant);
        ++observations;
        if (observations == 4) {
            assert(peer_turns && timer->state == OPAL_COMPLETE && output->state == OPAL_COMPLETE);
        }
        if (observations == 12) return OPAL_ASYNC_DONE;
    }
    instant = opal_async_sleep_ms(0);
    opal_async_wait(data, instant);
    return OPAL_ASYNC_WAIT;
}

int main(void) {
    int sink[2];
    assert(!pipe(sink));
    assert(dup2(sink[1], STDOUT_FILENO) == STDOUT_FILENO);
    close(sink[1]);
    queue.virtual_time = 1;
    queue.ready_budget = 4;
    output = opal_async_print_text_async("!");
    opal_async_schedule(&queue, output);
    opal_output_park(&queue, opal_async_take_ready(&queue));
    OpalOutputMailbox *box = &queue.output->mailbox;
    opal_worker_lock(&box->worker);
    while (box->state != OUTPUT_DONE) opal_worker_wait(&box->worker, -1);
    opal_worker_unlock(&box->worker);
    timer = opal_async_sleep_ms(1);
    opal_async_schedule(&queue, timer);
    opal_timer_park(&queue, opal_async_take_ready(&queue));
    queue.virtual_ms = 1;
    OpalAsyncTask *busy = opal_async_new(1, flood);
    OpalAsyncTask *other = opal_async_new(1, peer);
    opal_async_schedule(&queue, busy);
    opal_async_schedule(&queue, other);
    opal_async_drain(&queue);
    assert(observations == 12 && peer_turns >= observations);
    assert(!((OpalAsyncVoidResult *)opal_async_take(output))->error);
    assert(!((OpalAsyncVoidResult *)opal_async_take(timer))->error);
    char byte;
    assert(read(sink[0], &byte, 1) == 1 && byte == '!');
    close(sink[0]);
    opal_async_release(timer);
    opal_async_release(output);
    opal_async_release(busy);
    opal_async_release(other);
    return 0;
}
