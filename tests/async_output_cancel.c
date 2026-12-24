/* Make the cancellation race independent of worker timing: even if a write
 * has finished, the owner has not polled it yet. No provider owns a frame. */
#include <assert.h>
#include <unistd.h>

static OpalAsyncQueue q;
static OpalAsyncTask *active, *head, *middle, *tail, *survivor;
static OpalAsyncTicket ticket;

static int32_t cancel_packets(void *data) {
    (void)data;
    assert(q.output->active == active);
    ticket = active->registration;
    opal_async_request_stop(active);
    opal_async_request_stop(active);
    assert(opal_async_lookup(&q, ticket)->decision == OPAL_EVENT_CANCELLED);
    assert(active->state == OPAL_WAITING && !active->result);
    assert(((OpalOutputFrame *)opal_async_frame(active))->bytes);
    OpalAsyncTask *queued[] = {middle, head, tail};
    for (size_t i = 0; i < 3; ++i) {
        OpalAsyncTask *task = queued[i];
        opal_async_request_stop(task);
        assert(opal_async_child_cancelled(task));
        assert(!task->registration.generation && !task->next && !task->result);
        OpalOutputFrame *frame = opal_async_frame(task);
        assert(!frame->writer && !frame->bytes);
        opal_async_release(task);
    }
    assert(q.output->head == survivor && q.output->tail == survivor);
    assert(q.registrations.live == 2);
    return OPAL_ASYNC_DONE;
}

int main(void) {
    int sink[2];
    assert(!pipe(sink));
    assert(dup2(sink[1], STDOUT_FILENO) == STDOUT_FILENO);
    close(sink[1]);
    OpalStdoutWriter *writer = opal_stdout_writer_new();
    active = opal_async_writer_write_async(writer, "sent");
    head = opal_async_writer_write_async(writer, "head");
    middle = opal_async_writer_write_async(writer, "middle");
    survivor = opal_async_writer_write_async(writer, "kept");
    tail = opal_async_writer_write_async(writer, "tail");
    opal_rc_dec(writer);
    OpalAsyncTask *stop = opal_async_new(1, cancel_packets);
    opal_async_schedule(&q, active);
    opal_async_schedule(&q, head);
    opal_async_schedule(&q, middle);
    opal_async_schedule(&q, survivor);
    opal_async_schedule(&q, tail);
    opal_async_schedule(&q, stop);
    opal_async_drain(&q);
    assert(opal_async_child_cancelled(active) && !active->result);
    assert(!opal_async_lookup(&q, ticket));
    OpalOutputFrame *frame = opal_async_frame(active);
    assert(!frame->writer && !frame->bytes);
    assert(!((OpalAsyncVoidResult *)opal_async_take(survivor))->error);
    opal_async_release(survivor);
    opal_async_release(active);
    opal_async_release(stop);
    char text[24];
    assert(read(sink[0], text, sizeof(text)) == 8 && !memcmp(text, "sentkept", 8));
    close(sink[0]);
    return 0;
}
