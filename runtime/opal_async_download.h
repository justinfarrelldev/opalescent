/* A successful acquisition moves the packet from the cold exchange into
 * the response. Only the raw window and packet are visible to curl. */
#ifndef OPAL_ASYNC_DOWNLOAD_H
#define OPAL_ASYNC_DOWNLOAD_H

typedef struct {
    OpalHttpResponse response; /* Same status/header inspection ABI as buffered GET. */
    OpalHttpExchange transfer;
    int claimed, active;
} OpalDownload;

typedef struct {
    OpalHttpExchange exchange;
    OpalDownload *pending;
    int64_t began;
} OpalDownloadOpen;

typedef struct {
    OpalAsyncTimer poll;
    OpalDownload *owner;
    int requested, close;
    int64_t began;
} OpalDownloadAction;

/* Each header or body demand starts its own network budget. Never count
 * time parked in a callback waiting for the consumer's next request. */
static int opal_download_expired(int64_t began, OpalHttpPacket *packet, int ready) {
    /* Under the publication lock, compare an available event at its own
     * timestamp, or sample the clock while the result is still absent. */
    int64_t at = packet->stream->published;
    if (!ready && !packet->done && opal_monotonic_time_ms(&at)) return 1;
    return at < 0 || at < began || (uint64_t)at - (uint64_t)began >= OPAL_HTTP_DEADLINE_MS;
}

static int32_t opal_download_poll(OpalAsyncTimer *poll) {
    poll->armed = 0;
    poll->duration = 2;
    poll->drain_on_stop = 1;
    return OPAL_ASYNC_TIMER;
}

/* One retirement point, shared by failed opens, stopped pulls, iteration
 * cleanup and the enclosing using. Read the optional worker failure only
 * after publication, before releasing the packet. */
static int opal_download_retire(OpalHttpExchange *exchange, const char **worker_error) {
    OpalHttpLane *lane = exchange->lane;
    if (!lane) return 1;
    OpalHttpPacket *packet = exchange->packet;
    opal_worker_lock(&lane->worker);
    if (!packet->done) {
        packet->stopped = 1;
        opal_worker_signal(&lane->worker);
        opal_worker_unlock(&lane->worker);
        return 0;
    }
    if (lane->packet != packet) abort();
    if (worker_error) *worker_error = packet->error;
    lane->packet = NULL;
    opal_worker_unlock(&lane->worker);
    exchange->lane = NULL;
    free(packet->stream);
    opal_http_drop(exchange);
    return 1;
}

/* A normally observed worker failure retires in the same step. Any owner
 * error still pending at cancellation arose locally while draining. */
static void opal_download_note_failures(const char *owner_error, const char *worker_error) {
    if (owner_error) opal_async_stage_note(opal_current_task, owner_error, OPAL_CHILD_NOTE);
    if (worker_error) opal_async_stage_note(opal_current_task, worker_error, OPAL_CHILD_NOTE);
}

static int32_t opal_download_open(void *data) {
    OpalDownloadOpen *open = data;
    OpalHttpExchange *exchange = &open->exchange;
    OpalHttpPacket *packet = exchange->packet;
    int stop = opal_async_cancel_requested();
    if (!stop && !exchange->error && !exchange->lane) {
        exchange->error = opal_monotonic_time_ms(&open->began)
            ? "HttpDeadlineError" : opal_http_reserve(exchange);
        if (!exchange->error) {
            open->pending = calloc(1, sizeof(OpalDownload));
            packet->stream = calloc(1, sizeof(OpalHttpWindow));
            if (!open->pending || !packet->stream) {
                free(packet->stream);
                packet->stream = NULL;
                exchange->error = "AllocationFailureError";
            } else {
                packet->stream->lane = exchange->reservation;
                opal_http_dispatch(exchange);
            }
        }
    }
    if (!stop && !exchange->error) {
        OpalWorker *worker = &exchange->lane->worker;
        opal_worker_lock(worker);
        int ready = packet->stream->headers_ready;
        if (opal_download_expired(open->began, packet, ready)) exchange->error = "HttpDeadlineError";
        else if (packet->done) exchange->error = packet->error ? packet->error : "HttpProtocolError";
        opal_worker_unlock(worker);
        if (!ready && !exchange->error) return opal_download_poll(&exchange->poll);
        /* Published headers park the callback until demand or cancellation. */
        if (ready && !exchange->error) {
            OpalDownload *owner = open->pending;
            owner->response.status = packet->stream->status;
            owner->response.headers = opal_http_bytes(packet->headers, packet->header_length);
            if (owner->response.headers) {
                owner->transfer.packet = packet;
                owner->transfer.lane = exchange->lane;
                exchange->packet = NULL;
                exchange->lane = NULL;
                exchange->poll.result.value = owner;
                open->pending = NULL;
            } else exchange->error = "AllocationFailureError";
        }
    }
    if (exchange->lane) {
        const char *worker_error = NULL;
        if (!opal_download_retire(exchange, stop ? &worker_error : NULL))
            return opal_download_poll(&exchange->poll);
        /* Only a dispatched acquisition can have observed a failure before
         * stop. Do not report speculative validation of a cold request. */
        if (stop) opal_download_note_failures(exchange->error, worker_error);
    } else opal_http_drop(exchange);
    free(open->pending);
    if (stop) return OPAL_ASYNC_CANCELLED;
    exchange->poll.result.error = exchange->error;
    opal_async_publish(data, &exchange->poll.result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_get_stream(const char *uri) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalDownloadOpen), opal_download_open);
    opal_http_capture(task, OPAL_HTTP_GET, uri, 0);
    return task;
}

/* A rejected second iterator owns no lease, even if nested inside the
 * first loop. Its close must not disturb the original consumer. */
OpalDownload *opal_std_download_begin(OpalDownload *owner) {
    if (owner->claimed) return NULL;
    owner->claimed = owner->active = 1;
    return owner;
}

static int32_t opal_download_pull_step(void *data) {
    OpalDownloadAction *action = data;
    OpalDownload *owner = action->owner;
    OpalAsyncVoidResult *result = &action->poll.result;
    int stop = opal_async_cancel_requested();
    if (!owner) result->error = "HttpBodyConsumedError";
    else if (!stop && !result->error) {
        if (!owner->active) abort();
        OpalHttpPacket *packet = owner->transfer.packet;
        OpalHttpWindow *window = packet->stream;
        OpalWorker *worker = &window->lane->worker;
        opal_worker_lock(worker);
        if (!action->requested) {
            if (opal_monotonic_time_ms(&action->began)) result->error = "HttpDeadlineError";
            else {
                action->requested = window->demand = 1;
                opal_worker_signal(worker);
            }
        }
        size_t length = window->length;
        int done = packet->done;
        if (opal_download_expired(action->began, packet, length != 0)) result->error = "HttpDeadlineError";
        else if (done) result->error = packet->error;
        window->length = 0;
        opal_worker_unlock(worker);
        /* No new demand until the loop body completes. The callback still
         * owns its stack, but cannot overwrite these bytes during adoption. */
        if (length && !result->error) {
            result->value = opal_http_bytes(window->bytes, length);
            if (!result->value) result->error = "AllocationFailureError";
        } else if (!done && !result->error) return opal_download_poll(&action->poll);
    }
    const char *worker_error = NULL;
    if (owner && (stop || result->error)) {
        if (!opal_download_retire(&owner->transfer, stop ? &worker_error : NULL))
            return opal_download_poll(&action->poll);
    }
    if (stop) {
        if (owner) opal_download_note_failures(result->error, worker_error);
        return OPAL_ASYNC_CANCELLED;
    }
    opal_async_publish(data, result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_std_download_pull(OpalDownload *owner) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalDownloadAction), opal_download_pull_step);
    ((OpalDownloadAction *)opal_async_frame(task))->owner = owner;
    return task;
}

int32_t opal_std_download_take(OpalAsyncTask *task, void *out, size_t size, const char **failure) {
    if (size != sizeof(OpalBytes *) || task->resume != opal_download_pull_step) abort();
    OpalAsyncVoidResult *packet = opal_std_async_take_checked(task, offsetof(OpalAsyncVoidResult, error));
    *failure = packet->error;
    int32_t present = !packet->error && packet->value;
    if (present) memcpy(out, &packet->value, size);
    opal_async_release(task);
    return present;
}

static int32_t opal_download_cleanup(void *data) {
    OpalDownloadAction *action = data;
    OpalDownload *owner = action->owner;
    if (owner) {
        if (!opal_download_retire(&owner->transfer, NULL)) return opal_download_poll(&action->poll);
        if (action->close) {
            if (owner->active) abort();
            opal_rc_dec(owner->response.headers);
            free(owner);
        } else {
            if (!owner->active) abort();
            owner->active = 0;
        }
    }
    opal_async_publish(data, &action->poll.result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_std_download_end(OpalDownload *owner) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalDownloadAction), opal_download_cleanup);
    ((OpalDownloadAction *)opal_async_frame(task))->owner = owner;
    return task;
}

OpalAsyncTask *opal_std_download_close(OpalDownload *owner) {
    OpalAsyncTask *task = opal_std_download_end(owner);
    ((OpalDownloadAction *)opal_async_frame(task))->close = 1;
    return task;
}
#endif
