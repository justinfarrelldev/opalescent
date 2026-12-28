/* Included by async_tcp.c. Use real accepted descriptors and an artificial
 * handler to observe the full interval between factory call and final turn. */
typedef struct {
    OpalTcpHandle *listener;
    int made, active, peak, done, cancelled, dropped, fail;
} PeerRun;
typedef struct {
    OpalAsyncVoidResult result;
    PeerRun *run;
    OpalTcpHandle *peer;
    int index, turns;
} PeerHandler;

static int32_t peer_turn(void *data) {
    PeerHandler *handler = data;
    PeerRun *run = handler->run;
    check_fd(handler->peer->fd);
    int stopped = opal_async_loop_stop();
    if (!stopped && handler->turns++ < 12) return OPAL_ASYNC_YIELD;
    if (!stopped && run->fail && handler->index == 1) return OPAL_ASYNC_YIELD;
    if (!stopped && run->fail && handler->index == 2) {
        OpalAsyncTask *accept = run->listener->active;
        assert(accept && accept->state == OPAL_WAITING && accept->wait_queue == opal_running_queue);
        assert(opal_async_lookup(opal_running_queue, accept->registration));
        assert(opal_current_task->owner->state == OPAL_WAITING);
        handler->result.error = "HandlerFailure";
    }
    --run->active;
    ++run->done;
    if (stopped) {
        ++run->cancelled;
        return OPAL_ASYNC_CANCELLED;
    }
    opal_async_publish(data, &handler->result);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *peer_make(void *data, void *item) {
    PeerRun *run = data;
    assert(++run->active <= 2);
    if (run->active > run->peak) run->peak = run->active;
    OpalAsyncTask *task = opal_async_new(sizeof(PeerHandler), peer_turn);
    PeerHandler *handler = opal_async_frame(task);
    handler->run = run;
    handler->peer = *(OpalTcpHandle **)item;
    handler->index = ++run->made;
    if (run->made == 4) assert(!opal_std_tcp_close(run->listener));
    return task;
}
static void peer_drop(void *data) {
    PeerRun *run = data;
    assert(!run->active && !run->dropped++);
}
static void peer_dispose(void *packet) { assert(!((OpalAsyncVoidResult *)packet)->error); }

/* Fake distinct close errors so an inversion cannot hide behind two
 * identical TcpCloseError strings. Completion has no current task. */
static const char *fail_seal(void *source) { (void)source; return "ListenerClose"; }
static const char *fail_retire(void *item) { (void)item; return "PeerClose"; }
static void close_order(void) {
    const OpalScopedSource source = {.seal = fail_seal, .retire = fail_retire};
    OpalAsyncTask *owner = opal_async_new(sizeof(OpalEach), opal_each_step);
    OpalEach *each = opal_async_frame(owner);
    each->scoped = &source;
    opal_each_seal(each);
    opal_current_task = owner;
    OpalAsyncTask peer = {.admission = 1};
    opal_each_retire(each, &peer, &peer);
    owner->reporting = 2;
    opal_async_suppress("Sibling");
    OpalAsyncSuppressed *notes = owner->suppressed;
    assert(notes && notes->children == 1 && notes->count == 3);
    assert(!strcmp(notes->names[0], "Sibling"));
    assert(!strcmp(notes->names[1], "ListenerClose"));
    assert(!strcmp(notes->names[2], "PeerClose"));
    for (int i = 0; i < 7; ++i) opal_async_suppress("LaterSibling");
    assert(notes->children == 8 && notes->count == 8 && notes->omitted == 2);
    opal_current_task = NULL;
    opal_async_drop_cold(owner);

    /* A close originally selected as primary is displaced by an inherited
     * stop. Its execution preceded sealing, not the final publication. */
    owner = opal_async_new(sizeof(OpalEach), opal_each_step);
    each = opal_async_frame(owner);
    each->scoped = &source;
    opal_current_task = owner;
    opal_each_retire(each, &peer, &peer);
    assert(each->primary_close && each->sealed);
    owner->state = OPAL_RUNNING;
    owner->stop_requested = 1;
    opal_async_suppress("Sibling");
    assert(opal_each_publish(each) == OPAL_ASYNC_CANCELLED);
    notes = owner->suppressed;
    assert(notes && notes->children == 1 && notes->count == 3);
    assert(!strcmp(notes->names[0], "Sibling"));
    assert(!strcmp(notes->names[1], "PeerClose"));
    assert(!strcmp(notes->names[2], "ListenerClose"));
    opal_current_task = NULL;
    owner->state = OPAL_COMPLETE;
    opal_async_release(owner);
}

static void stop_accepted_peer(void) {
    OpalTcpHandle *listener = complete(opal_async_listen_tcp("127.0.0.1:0"), NULL);
    PeerRun run = {.listener = listener};
    int client = dial(listener->address);
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    OpalAsyncTask *owner = opal_std_tcp_each(listener, 1, &run, peer_make, peer_drop, peer_dispose, 1);
    opal_async_schedule(&queue, owner);
    opal_current_task = opal_async_take_ready(&queue);
    assert(opal_async_dispatch(owner) == OPAL_ASYNC_MAP_WAIT);
    owner->state = OPAL_WAITING;
    OpalAsyncTask *pull = opal_current_task = opal_async_take_ready(&queue);
    assert(opal_async_dispatch(pull) == OPAL_ASYNC_DONE);
    opal_current_task = NULL;
    opal_async_complete(&queue, pull);
    assert(!run.made && owner->state == OPAL_READY && pull->result);
    opal_async_request_stop(owner);
    opal_async_drain(&queue);
    assert(!run.made && run.dropped && owner->cancelled && listener->fd == -1);
    char byte;
    assert(!recv(client, &byte, 1, MSG_DONTWAIT));
    close(client);
    opal_async_release(owner);
    opal_running_queue = NULL;
    opal_rc_dec(listener);
}

static void concurrent_peers(int failing) {
    OpalTcpHandle *listener = complete(opal_async_listen_tcp("127.0.0.1:0"), NULL);
    PeerRun run = {.listener = listener, .fail = failing};
    OpalAsyncTask *cold = opal_std_tcp_each(listener, 2, &run, peer_make, peer_drop, peer_dispose, 1);
    opal_async_drop_cold(cold);
    assert(run.dropped && !run.made && listener->fd >= 0);
    run.dropped = 0;
    int clients[4];
    int count = failing ? 2 : 4;
    for (int i = 0; i < count; ++i) clients[i] = dial(listener->address);
    /* Leave one spare permit in the failure case so the pump blocks in
     * accept rather than waiting at capacity for one of the two handlers. */
    int limit = failing ? 3 : 2;
    complete(opal_std_tcp_each(listener, limit, &run, peer_make, peer_drop, peer_dispose, 1),
             failing ? "HandlerFailure" : NULL);
    assert(run.peak == 2 && run.made == count && run.done == count && run.dropped);
    assert(run.cancelled == failing);
    assert(listener->fd == -1 && !listener->active);
    for (int i = 0; i < count; ++i) {
        char byte;
        assert(!recv(clients[i], &byte, 1, MSG_DONTWAIT));
        close(clients[i]);
    }
    opal_rc_dec(listener);
    if (failing) puts("TCP each: handler failure woke the pump, closed the parked accept and joined its sibling");
}
