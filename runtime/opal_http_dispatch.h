/* Reserve a handler permit before accepting a peer, not after its head
 * arrives. Each session serializes its own callbacks and retains its own
 * unread suffix. The outer each dispatcher closes the peer after join. */
#ifndef OPAL_HTTP_DISPATCH_H
#define OPAL_HTTP_DISPATCH_H
#if !OPAL_WINDOWS

typedef struct {
    void *callback;
    OpalEachFactory make;
    void (*drop)(void *), (*dispose)(void *);
} OpalServerHandlers;

typedef enum { OPAL_SERVER_NEXT, OPAL_SERVER_HEAD, OPAL_SERVER_CALL, OPAL_SERVER_REJECT } OpalServerState;
typedef struct {
    OpalAsyncVoidResult result;
    OpalServerHandlers *handlers; /* Borrowed from the structured owner. */
    OpalServerExchange *exchange;
    OpalAsyncTask *child;
    OpalServerState state;
} OpalServerSession;

static void opal_server_handlers_drop(void *data) {
    OpalServerHandlers *handlers = data;
    handlers->drop(handlers->callback);
    free(handlers);
}

static void opal_server_session_drop(void *data) {
    OpalServerSession *session = data;
    if (session->child) abort();
    if (session->exchange) opal_rc_dec(session->exchange);
}

/* Internal head reads and automatic rejection writes both return checked
 * void. No success packet carries the borrowed exchange itself. */
static void opal_server_dispose(void *data) {
    OpalAsyncVoidResult *packet = data;
    if (!packet->error) return;
    opal_async_suppress(packet->error);
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    opal_string_release((char *)packet->error);
#endif
}

static int32_t opal_server_done(OpalServerSession *session, const char *error) {
    opal_server_session_drop(session);
    session->result.error = error;
    if (opal_current_task->test_failure || opal_current_task->stop_requested) {
        opal_server_dispose(&session->result);
        return opal_current_task->test_failure ? OPAL_ASYNC_DONE : OPAL_ASYNC_CANCELLED;
    }
    opal_async_publish(session, &session->result);
    return OPAL_ASYNC_DONE;
}

static int32_t opal_server_wait(OpalServerSession *session, OpalAsyncTask *child, OpalServerState state) {
    if (state != OPAL_SERVER_CALL) {
        child = opal_async_timeout(child, 5000, sizeof(void *), offsetof(OpalAsyncVoidResult, error),
                                   1, opal_server_dispose);
    }
    session->child = child;
    session->state = state;
    opal_async_wait(session, child);
    return OPAL_ASYNC_WAIT;
}

static int32_t opal_server_handle(OpalServerSession *session) {
    OpalServerExchange *exchange = session->exchange;
    if (!exchange->status || exchange->peer->listener->stopped) return opal_server_done(session, NULL);
    if (exchange->status != 1) {
        OpalBytes *empty = opal_bytes_try_storage(0, 1);
        if (!empty) return opal_server_done(session, "AllocationFailureError");
        OpalAsyncTask *reject = opal_std_http_respond(exchange, exchange->status, "text/plain", empty);
        opal_rc_dec(empty);
        return opal_server_wait(session, reject, OPAL_SERVER_REJECT);
    }
    OpalServerHandlers *handlers = session->handlers;
    OpalAsyncTask *job = handlers->make(handlers->callback, &exchange);
    if (!job) {
        if (!opal_current_task->test_failure) abort();
        return opal_server_done(session, NULL);
    }
    return opal_server_wait(session, job, OPAL_SERVER_CALL);
}

static int32_t opal_server_session_step(void *data) {
    OpalServerSession *session = data;
    OpalServerExchange *exchange = session->exchange;
    if (!exchange) return opal_server_done(session, "AllocationFailureError");
    if (session->child) {
        OpalAsyncTask *child = session->child;
        session->child = NULL;
        child->dispose_result = session->state == OPAL_SERVER_CALL ? session->handlers->dispose : opal_server_dispose;
        if (child->test_failure || opal_async_cancel_requested()) {
            opal_async_dispose(child);
            return opal_server_done(session, NULL);
        }
        /* Infallible void handlers publish no packet. A failed callback
         * transfers its error and provider pins before its frame retires. */
        const char *error = NULL;
        if (child->result) {
            OpalAsyncVoidResult *out = child->result;
            error = out->error;
        }
        /* A successful void packet has no provider-dependent payload.
         * Retire its pins here, not at the end of a keep-alive session. */
        if (error) {
            opal_async_take_forwarded(child, 1);
            opal_async_release(child);
        } else opal_async_dispose(child);
        /* A peer may disappear while sending its head or reading a protocol
         * rejection. Only those internal transport operations are isolated:
         * faults in the application handler still reach its supervisor. */
        if (error && session->state != OPAL_SERVER_CALL &&
            (!strcmp(error, "TimeoutError") || !strcmp(error, "TcpReadError") ||
             !strcmp(error, "TcpWriteError"))) {
            opal_string_release((char *)error);
            return opal_server_done(session, NULL);
        }
        if (error) return opal_server_done(session, error);
        if (session->state == OPAL_SERVER_HEAD) return opal_server_handle(session);
        if (session->state == OPAL_SERVER_REJECT || !exchange->finished || exchange->retire ||
            !exchange->consumed || exchange->peer->listener->stopped) return opal_server_done(session, NULL);
        opal_server_reset(exchange);
    }
    if (exchange->peer->listener->stopped) return opal_server_done(session, NULL);
    return opal_server_wait(session, opal_server_next(exchange), OPAL_SERVER_HEAD);
}

static OpalAsyncTask *opal_server_make(void *data, void *item) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalServerSession), opal_server_session_step);
    OpalServerSession *session = opal_async_frame(task);
    session->handlers = data;
    session->exchange = opal_server_exchange(*(OpalTcpHandle **)item);
    opal_async_set_cold_drop(task, opal_server_session_drop);
    return task;
}

OpalAsyncTask *opal_std_http_each(OpalTcpHandle *listener, int32_t limit,
        void *callback, OpalEachFactory make, void (*drop)(void *),
        void (*dispose)(void *), int32_t checked) {
    OpalServerHandlers *handlers = malloc(sizeof(*handlers));
    if (!handlers) abort();
    *handlers = (OpalServerHandlers){ callback, make, drop, dispose };
    OpalAsyncTask *owner = opal_std_tcp_each(listener, limit, handlers, opal_server_make,
                                            opal_server_handlers_drop, opal_server_dispose, checked);
    opal_async_pin_callable(owner, (const void *)make);
    opal_async_pin_callable(owner, (const void *)drop);
    opal_async_pin_callable(owner, (const void *)dispose);
    return owner;
}
#endif
#endif
