/* One local wait per suspended send or pull. Intrusive links belong to the
 * owning executor only. No external provider can refer to a frame address. */
#ifndef OPAL_ASYNC_CHANNEL_WAIT_H
#define OPAL_ASYNC_CHANNEL_WAIT_H
struct OpalChannelWait {
    OpalChannelEndpoint *endpoint;
    OpalChannelPacket *packet;
    OpalChannelWait *previous, *next;
    OpalAsyncQueue *queue;
    OpalAsyncTicket ticket;
    OpalChannelStatus status;
    OpalAsyncVoidResult result;
    /* A zero-sized product has a valid error field at offset zero. */
    int typed_response;
    size_t response_size, response_error;
    max_align_t response[];
};

/* Adopt each provider into the task that will actually read the item. */
static void opal_channel_adopt(OpalAsyncTask *task, OpalChannelPacket *packet) {
    opal_async_adopt_provider(task, packet->data_module);
    packet->data_module = NULL;
    for (size_t i = 0; i < packet->leaf_count; ++i) {
        opal_async_adopt_provider(task, packet->leaves[i].module);
        packet->leaves[i].module = NULL;
    }
}

/* The destination is not yet visible to cancellation or cleanup. Transfer
 * the packet's only initialized share and pins before retiring its shell. */
static void opal_channel_unpack(OpalChannelPacket *packet, void *destination, size_t size) {
    if (packet->size != size || !opal_current_task) abort();
    if (size) memcpy(destination, packet->payload, size);
    opal_channel_adopt(opal_current_task, packet);
    packet->drop = NULL;
    opal_std_channel_dispose(packet);
}

/* Detach before scheduling. A cancellation that arrives after a commit
 * finds no pending ticket and cannot release the channel's share. */
static void opal_channel_wake(OpalChannelWait *wait, OpalChannelStatus status) {
    OpalChannel *channel = wait->endpoint->channel;
    OpalAsyncQueue *q = wait->queue;
    OpalAsyncDecision decision = status == OPAL_CHANNEL_PENDING ? OPAL_EVENT_CANCELLED : OPAL_EVENT_COMPLETED;
    if (!opal_async_decide(q, wait->ticket, decision)) abort();
    if (wait->endpoint->sender) {
        --wait->endpoint->blocked;
        if (wait->previous) wait->previous->next = wait->next;
        else channel->first = wait->next;
        if (wait->next) wait->next->previous = wait->previous;
        else channel->last = wait->previous;
        wait->previous = wait->next = NULL;
    } else {
        if (channel->reader != wait) abort();
        channel->reader = NULL;
    }
    wait->status = status;
    OpalAsyncTask *task = opal_async_drain_ticket(q, wait->ticket);
    if (!task || opal_async_frame(task) != wait) abort();
    wait->queue = NULL;
    opal_async_schedule(q, task);
}

/* Only a direct wrapper is decided by this transfer. A deadline on
 * enclosing user code still covers subsequent work and cleanup. */
static void opal_channel_commit(OpalAsyncTask *task) {
    if (task->waiter && task->waiter->resume == opal_deadline_step) {
        OpalDeadline *wrapper = opal_async_frame(task->waiter);
        opal_timer_cancel(opal_running_queue, wrapper->alarm);
    }
}

/* A peer can make a transfer possible before the executor polls timers.
 * Sample the inherited deadline at the transfer, not on the next turn.
 * Firing it synchronously disarms this wait and possibly its siblings. */
static void opal_channel_transfer(OpalChannelWait *wait) {
    OpalAsyncRegistration *slot = opal_async_lookup(wait->queue, wait->ticket);
    if (!slot || slot->decision != OPAL_EVENT_PENDING) abort();
    OpalAsyncTask *task = slot->owner;
    if (task->deadline_owner) {
        if (opal_running_queue != wait->queue) abort();
        opal_deadline_poll(task);
        if (!wait->queue) return;
    }
    OpalChannelStatus status = wait->endpoint->sender
        ? opal_channel_push(wait->endpoint, &wait->packet)
        : opal_channel_pop(wait->endpoint, &wait->packet);
    if (status == OPAL_CHANNEL_PENDING) return;
    opal_channel_commit(task);
    opal_channel_wake(wait, status);
}

/* A byte reservation can release more than one slot. Admit the oldest
 * writer now; its next turn can promote another, avoiding an unbounded
 * synchronous cascade. Neither smaller nor newer packets jump the queue. */
static void opal_channel_progress(OpalChannel *channel) {
    if (channel->pumping) return;
    channel->pumping = 1;
    if (channel->reader) opal_channel_transfer(channel->reader);
    if (channel->first) opal_channel_transfer(channel->first);
    channel->pumping = 0;
}

static void opal_channel_closed(OpalChannelEndpoint *endpoint) {
    OpalChannel *channel = endpoint->channel;
    /* Most senders are dropped on a completed operation. Their last share
     * cannot still own a waiter, so avoid scanning unrelated producers. */
    OpalChannelWait *first = endpoint->sender && !endpoint->blocked ? NULL : channel->first;
    for (OpalChannelWait *wait = first, *next; wait; wait = next) {
        next = wait->next;
        if (!endpoint->sender || endpoint == wait->endpoint) opal_channel_transfer(wait);
        /* Deadline delivery may also disarm the saved sibling. A ready
         * frame stays alive, but its former queue links are no longer valid. */
        if (next && !next->queue) next = channel->first;
    }
    opal_channel_progress(channel);
}

/* The peer may have deposited a response before first dispatch or at our
 * deadline. Close now, but move that packet to the stopped frame for
 * disposal on its next turn. Dropping a nested sender inside a stop walk
 * could re-enter a sibling under the same already-disarmed alarm. */
static void opal_reply_stop(void *data) {
    OpalChannelWait *wait = data;
    if (wait->endpoint->channel->head &&
        opal_channel_pop(wait->endpoint, &wait->packet) != OPAL_CHANNEL_OK) abort();
    opal_std_channel_close(wait->endpoint);
}

static void opal_channel_cancel(OpalAsyncQueue *queue, OpalAsyncTask *task) {
    OpalChannelWait *wait = opal_async_frame(task);
    if (wait->queue != queue || !task->stop_requested) abort();
    /* A recursive stop walks siblings synchronously. Do not promote a later
     * sibling in the middle of disarming the same subtree. */
    opal_channel_wake(wait, OPAL_CHANNEL_PENDING);
    if (wait->endpoint->channel->reply) opal_reply_stop(wait);
}

static void opal_channel_retire(void *data) {
    OpalChannelWait *wait = data;
    if (wait->queue) abort();
    if (wait->packet) opal_std_channel_dispose(wait->packet);
    wait->packet = NULL;
    opal_std_channel_release(wait->endpoint);
    wait->endpoint = NULL;
}

static int32_t opal_channel_step(void *data) {
    OpalChannelWait *wait = data;
    OpalChannelEndpoint *endpoint = wait->endpoint;
    OpalChannel *channel = endpoint->channel;
    if (wait->status == OPAL_CHANNEL_PENDING) {
        if (opal_async_loop_stop()) {
            opal_channel_progress(channel);
            opal_channel_retire(data);
            return OPAL_ASYNC_CANCELLED;
        }
        if (!endpoint->sender) {
            wait->status = opal_channel_pop(endpoint, &wait->packet);
        } else if (!channel->first || endpoint->closed || channel->receiver_closed ||
                   wait->packet->charge > channel->byte_limit) {
            wait->status = opal_channel_push(endpoint, &wait->packet);
        }
        if (wait->status == OPAL_CHANNEL_PENDING) return OPAL_ASYNC_CHANNEL_WAIT;
        opal_channel_commit(opal_current_task);
    }
    if (wait->status == OPAL_CHANNEL_OK && !endpoint->sender) {
        wait->result.value = wait->packet;
        wait->packet = NULL;
    } else if (wait->status == OPAL_CHANNEL_END && channel->reply) wait->result.error = "ReplyMissingError";
    else if (wait->status == OPAL_CHANNEL_CLOSED) wait->result.error = "ReceiverClosedError";
    else if (wait->status == OPAL_CHANNEL_OVERSIZE) wait->result.error = "ChannelMessageTooLargeError";
    else if (wait->status == OPAL_CHANNEL_ALLOCATION_FAILED) wait->result.error = "AllocationFailureError";
    void *outcome = &wait->result;
    if (wait->typed_response) {
        outcome = wait->response;
        if (!wait->result.error) {
            opal_channel_unpack(wait->result.value, outcome, wait->response_size);
            wait->result.value = NULL;
        }
        memcpy((unsigned char *)outcome + wait->response_error, &wait->result.error, sizeof(wait->result.error));
    }
    opal_channel_progress(channel);
    opal_channel_retire(data);
    opal_async_publish(data, outcome);
    return OPAL_ASYNC_DONE;
}

static void opal_channel_park(OpalAsyncQueue *queue, OpalAsyncTask *task) {
    if (task->resume != opal_channel_step) abort();
    OpalChannelWait *wait = opal_async_frame(task);
    OpalChannel *channel = wait->endpoint->channel;
    wait->queue = queue;
    wait->ticket = opal_async_arm(queue, task);
    task->cancel_wait = opal_channel_cancel;
    if (wait->endpoint->sender) {
        ++wait->endpoint->blocked;
        wait->previous = channel->last;
        if (channel->last) channel->last->next = wait;
        else channel->first = wait;
        channel->last = wait;
    } else {
        if (channel->reader) abort();
        channel->reader = wait;
    }
}

static OpalAsyncTask *opal_channel_frame(OpalChannelEndpoint *endpoint, OpalChannelPacket *packet, size_t extra) {
    if (extra > SIZE_MAX - sizeof(OpalChannelWait)) abort();
    OpalAsyncTask *task = opal_async_new(sizeof(OpalChannelWait) + extra, opal_channel_step);
    OpalChannelWait *wait = opal_async_frame(task);
    /* A normal pull borrows the iterator's endpoint. Receiving a reply
     * instead moves the caller's sole share into this cold operation. */
    if (!endpoint->channel->reply) opal_std_channel_retain(endpoint);
    wait->endpoint = endpoint;
    wait->packet = packet;
    wait->status = OPAL_CHANNEL_PENDING;
    opal_async_set_cold_drop(task, opal_channel_retire);
    return task;
}

static OpalAsyncTask *opal_channel_operation(OpalChannelEndpoint *endpoint, OpalChannelPacket *packet) {
    return opal_channel_frame(endpoint, packet, 0);
}

OpalAsyncTask *opal_std_channel_send(OpalChannelEndpoint *sender, OpalChannelPacket *packet) {
    if (!sender->sender || sender->channel->reply || !packet) abort();
    return opal_channel_operation(sender, packet);
}

OpalAsyncTask *opal_std_channel_next(OpalChannelEndpoint *receiver) {
    if (receiver->sender || receiver->channel->reply) abort();
    return opal_channel_operation(receiver, NULL);
}

/* A single response slot needs neither backpressure nor a second allocation
 * at delivery. Losing its unique sender is a checked error, not EOF. */
int32_t opal_std_reply_open(OpalChannelEndpoint **sender, OpalChannelEndpoint **receiver) {
    if (!opal_std_channel_open(1, SIZE_MAX, sender, receiver)) return 0;
    (*sender)->channel->reply = 1;
    return 1;
}

const char *opal_std_send_reply(OpalChannelEndpoint *sender, OpalChannelPacket *packet) {
    if (!sender->channel->reply || sender->shares != 1) abort();
    OpalChannelStatus status = opal_channel_push(sender, &packet);
    if (status != OPAL_CHANNEL_OK && status != OPAL_CHANNEL_CLOSED) abort();
    opal_std_channel_release(sender);
    if (packet) opal_std_channel_dispose(packet);
    return status == OPAL_CHANNEL_OK ? NULL : "ReceiverClosedError";
}

OpalAsyncTask *opal_std_receive_reply(OpalChannelEndpoint *receiver) {
    if (receiver->sender || !receiver->channel->reply || receiver->shares != 1) abort();
    OpalAsyncTask *task = opal_channel_operation(receiver, NULL);
    task->stop_before_dispatch = opal_reply_stop;
    return task;
}
#endif
