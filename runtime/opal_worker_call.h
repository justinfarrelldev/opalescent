/* A generated thunk receives a domain-local view, not the submitter's
 * frame. Raw slots carry either scalar bits or independent byte copies.
 * No pointer to a language value is ever installed in the shared packet. */
#ifndef OPAL_WORKER_CALL_H
#define OPAL_WORKER_CALL_H
#include "opal_transfer_error.h"

typedef struct {
    uint64_t word;
    char *bytes;
    size_t size;
} OpalWorkSlot;

typedef struct {
    OpalTransferError errors[OPAL_ERROR_MAX_SUPPRESSED];
    size_t count, omitted;
} OpalWorkCleanup;

typedef struct {
    OpalWork work;
    void (*entry)(void *);
    OpalTransferError failure;
    OpalWorkCleanup *cleanup;
    OpalWorkSlot output;
    int32_t count;
    OpalWorkSlot inputs[];
} OpalWorkPacket;

typedef struct {
    OpalWorkPacket *packet;
    char **strings;
} OpalWorkView;

/* The task retains the original frozen inputs until admission. Limit
 * simultaneous copies, including results waiting for their owner to run. */
typedef struct {
    OpalAsyncTimer poll;
    OpalWorkPacket *packet;
    size_t copied, input_bytes;
    int32_t index, measured;
    int charged;
    int blocking, result_kind, reserved, submitted, joined;
    char *captures[];
} OpalWorkRequest;

/* Independent budgets prevent a stalled blocking call from starving CPU
 * submissions. Each admitted job reserves an output allowance until the
 * owner drains it, so a worker never waits for result-buffer capacity.
 * Error graphs have their own stricter per-identity limit. */
enum { OPAL_WORK_INPUT_LIMIT = 64 * 1024 * 1024, OPAL_WORK_OUTPUT_LIMIT = 16 * 1024 * 1024 };
static OPAL_THREAD_LOCAL size_t opal_work_bytes[2];
static OPAL_THREAD_LOCAL unsigned opal_work_reserved[2];
static OPAL_THREAD_LOCAL OpalWorkPool opal_cpu_pool, opal_blocking_pool;

uint64_t opal_std_work_word(OpalWorkView *view, int32_t index) {
    if (index < 0 || index >= view->packet->count) abort();
    return view->packet->inputs[index].word;
}

char *opal_std_work_text(OpalWorkView *view, int32_t index) {
    if (index < 0 || index >= view->packet->count || !view->strings[index]) abort();
    return view->strings[index];
}

void opal_std_work_return_word(OpalWorkView *view, uint64_t value) {
    view->packet->output.word = value;
}

/* These two calls consume the callee's single outgoing managed share.
 * Bookkeeping exhaustion is not a fabricated application error. */
void opal_std_work_return_error(OpalWorkView *view, char *error) {
    if (!opal_transfer_error_export(&view->packet->failure, error)) abort();
    opal_string_release(error);
}

enum { OPAL_WORK_CHUNK = 16384 };
static int opal_work_copy(char *dest, const char *src, size_t size) {
    while (size) {
        if (opal_work_stopping()) return 0;
        size_t n = size < OPAL_WORK_CHUNK ? size : OPAL_WORK_CHUNK;
        memcpy(dest, src, n);
        dest += n;
        src += n;
        size -= n;
    }
    return 1;
}

void opal_std_work_return_text(OpalWorkView *view, char *text) {
    OpalWorkSlot *slot = &view->packet->output;
    while (!opal_work_stopping()) {
        size_t n = strnlen(text + slot->size, OPAL_WORK_CHUNK);
        if (n >= OPAL_WORK_OUTPUT_LIMIT - slot->size)
            opal_runtime_error("worker output exceeds transfer allocation limit (16 MiB); partition the result");
        slot->size += n;
        if (n == OPAL_WORK_CHUNK) continue;
        ++slot->size;
        slot->bytes = malloc(slot->size);
        if (!slot->bytes) abort();
        opal_work_copy(slot->bytes, text, slot->size);
        break;
    }
    opal_string_release(text);
}

static void opal_work_invoke(OpalWork *work) {
    OpalWorkPacket *packet = (OpalWorkPacket *)work;
    OpalWorkView view = {packet, calloc((size_t)packet->count, sizeof(char *))};
    if (packet->count && !view.strings) abort();
    /* Only the synchronous unwind ABI uses this local sentinel. It has
     * no scheduler, continuation, wait ticket or borrowed parent task. */
    OpalAsyncTask local = {0};
    local.state = OPAL_RUNNING;
    if (opal_current_task || opal_running_queue) abort();
    opal_current_task = &local;
    for (int32_t i = 0; i < packet->count; ++i) {
        OpalWorkSlot *slot = &packet->inputs[i];
        if (!slot->bytes) continue;
        view.strings[i] = opal_std_string_alloc_private(slot->size);
        if (!view.strings[i]) abort();
        if (!opal_work_copy(view.strings[i], slot->bytes, slot->size)) break;
    }
    if (!opal_work_stopping()) packet->entry(&view);
    if (local.first_child || local.shield_depth) abort();
    /* Generated synchronous unwinds leave real cleanup errors on their
     * sentinel, not in the helper's unused return placeholder. Keep them
     * separate until the owner arbitrates explicit vs inherited stop. */
    if (local.suppressed) {
        OpalWorkCleanup *cleanup = calloc(1, sizeof(*cleanup));
        if (!cleanup || local.suppressed->children) abort();
        cleanup->count = local.suppressed->count;
        cleanup->omitted = local.suppressed->omitted;
        for (size_t i = 0; i < cleanup->count; ++i)
            if (!opal_transfer_error_export(&cleanup->errors[i], local.suppressed->names[i])) abort();
        packet->cleanup = cleanup;
        opal_async_drop_notes(&local);
    }
    opal_current_task = NULL;
    for (int32_t i = 0; i < packet->count; ++i) opal_string_release(view.strings[i]);
    free(view.strings);
}

static void opal_work_drop(void *frame) {
    OpalWorkRequest *request = frame;
    if (request->submitted && !request->joined) abort();
    OpalWorkPacket *packet = request->packet;
    for (int32_t i = 0; i < packet->count; ++i) {
        opal_string_release(request->captures[i]);
        free(packet->inputs[i].bytes);
    }
    if (packet->cleanup) {
        for (size_t i = 0; i < packet->cleanup->count; ++i)
            opal_transfer_error_drop(&packet->cleanup->errors[i]);
        free(packet->cleanup);
    }
    opal_transfer_error_drop(&packet->failure);
    free(packet->output.bytes);
    free(packet);
    request->packet = NULL;
    if (request->charged) opal_work_bytes[request->blocking] -= request->input_bytes;
    if (request->reserved) --opal_work_reserved[request->blocking];
}

/* Measure the complete call before allocating any raw input. Incremental
 * reservations could deadlock two jobs each holding half the budget. A
 * single impossible request follows the infallible allocation policy. */
static int opal_work_measure(OpalWorkRequest *request) {
    OpalWorkPacket *packet = request->packet;
    size_t budget = OPAL_WORK_CHUNK;
    while (request->measured < packet->count) {
        int32_t index = request->measured;
        const char *text = request->captures[index];
        if (text) {
            OpalWorkSlot *slot = &packet->inputs[index];
            size_t n = strnlen(text + slot->size, budget);
            size_t bytes = n == budget ? n : n + 1;
            if (bytes > OPAL_WORK_INPUT_LIMIT - request->input_bytes)
                opal_runtime_error("worker input exceeds transfer allocation limit (64 MiB); partition the arguments");
            request->input_bytes += bytes;
            slot->size += bytes;
            if (n == budget) return 0;
            budget -= bytes;
        }
        ++request->measured;
        if (!budget) return 0;
    }
    return 1;
}

/* Copy at most one chunk per turn. No runtime view of a partially copied
 * argument is published. */
static int opal_work_prepare(OpalWorkRequest *request) {
    OpalWorkPacket *packet = request->packet;
    while (request->index < packet->count) {
        char *source = request->captures[request->index];
        OpalWorkSlot *slot = &packet->inputs[request->index];
        if (source) {
            if (!slot->bytes) {
                slot->bytes = malloc(slot->size);
                if (!slot->bytes) abort();
            }
            size_t left = slot->size - request->copied;
            size_t n = left < OPAL_WORK_CHUNK ? left : OPAL_WORK_CHUNK;
            memcpy(slot->bytes + request->copied, source + request->copied, n);
            request->copied += n;
            if (request->copied < slot->size) return 0;
            request->copied = 0;
            opal_string_release(source);
            request->captures[request->index++] = NULL;
            return request->index == packet->count;
        }
        ++request->index;
    }
    return 1;
}

/* Serialize queued cancellation with worker claim immediately. Waiting
 * until the next timer turn would let an idle worker start cancelled I/O. */
static void opal_work_stop(void *frame) {
    OpalWorkRequest *request = frame;
    opal_pool_poll(&request->packet->work, 1);
}

static char *opal_work_failure(OpalWorkPacket *packet, int inherited) {
    char *primary = NULL;
    if (packet->failure.bytes) {
        char *error = opal_transfer_error_import(&packet->failure);
        if (!error) abort();
        if (inherited) {
            opal_async_suppress(error);
            opal_string_release(error);
        } else primary = error;
    }
    OpalWorkCleanup *cleanup = packet->cleanup;
    if (!cleanup) return primary;
    for (size_t i = 0; i < cleanup->count; ++i) {
        char *error = opal_transfer_error_import(&cleanup->errors[i]);
        if (!error) abort();
        if (inherited) {
            opal_async_suppress_cleanup(error);
            opal_string_release(error);
        } else if (primary) opal_error_suppress_owned(primary, error);
        else primary = error;
    }
    if (cleanup->omitted) {
        if (inherited) opal_current_task->suppressed->omitted += cleanup->omitted;
        else opal_error_find_meta(primary)->truncation.suppressed_count = 1;
    }
    return primary;
}

/* Generated ABI: checked void and checked values both have an error
 * field. An infallible result never has a place for a cleanup error. */
enum { OPAL_WORK_VALUE, OPAL_WORK_VOID, OPAL_WORK_CHECKED };

static int32_t opal_work_step(void *frame) {
    OpalWorkRequest *request = frame;
    OpalWorkPacket *packet = request->packet;
    int stop = opal_async_loop_stop();
    request->poll.armed = 0;
    if (!request->submitted && !stop) {
        if (!request->reserved) {
            unsigned *used = &opal_work_reserved[request->blocking];
            if (*used >= OPAL_WORK_WIDTH + OPAL_WORK_BACKLOG) return OPAL_ASYNC_TIMER;
            ++*used;
            request->reserved = 1;
        }
        if (!request->charged) {
            if (!opal_work_measure(request)) return OPAL_ASYNC_YIELD;
            size_t *bytes = &opal_work_bytes[request->blocking];
            if (request->input_bytes > OPAL_WORK_INPUT_LIMIT - *bytes) return OPAL_ASYNC_TIMER;
            *bytes += request->input_bytes;
            request->charged = 1;
        }
        if (!opal_work_prepare(request)) return OPAL_ASYNC_YIELD;
        OpalWorkPool *pool = request->blocking ? &opal_blocking_pool : &opal_cpu_pool;
        /* Real clocks are comparable across domains. Replay clocks stay
         * on the owner, which publishes stop through the synchronized bit. */
        if (opal_running_queue && !opal_running_queue->virtual_time) {
            if (opal_current_task->deadline_owner) packet->work.expires_at = opal_current_task->expires_at;
            if (!packet->work.grace) packet->work.grace = opal_group_work_grace(opal_current_task);
        }
        int admitted = opal_pool_submit(pool, &packet->work);
        if (admitted < 0) abort();
        request->submitted = admitted;
        if (admitted) opal_current_task->notify_worker_stop = opal_work_stop;
        return OPAL_ASYNC_TIMER;
    }
    if (request->submitted && !request->joined) {
        if (!opal_pool_poll(&packet->work, stop)) return OPAL_ASYNC_TIMER;
        opal_current_task->notify_worker_stop = NULL;
        request->joined = 1;
        /* A worker can see expiry between our first check and acquiring
         * the mailbox lock. Never import its interrupted output prefix. */
        stop = opal_async_loop_stop();
    }
    OpalAsyncVoidResult *result = &request->poll.result;
    if (packet->failure.bytes || packet->cleanup) {
        /* An explicit cancel still observes a real checked failure. */
        stop = request->result_kind != OPAL_WORK_CHECKED || opal_async_cleanup_stop();
        result->error = opal_work_failure(packet, stop);
    } else if (stop) opal_string_release(result->value);
    else if (packet->output.bytes) {
        size_t offset = request->copied;
        if (!offset) result->value = opal_std_string_alloc_private(packet->output.size);
        if (!result->value) abort();
        size_t left = packet->output.size - offset;
        size_t n = left < OPAL_WORK_CHUNK ? left : OPAL_WORK_CHUNK;
        memcpy((char *)result->value + offset, packet->output.bytes + offset, n);
        request->copied += n;
        if (request->copied < packet->output.size) return OPAL_ASYNC_YIELD;
    } else {
        _Static_assert(sizeof(result->value) == sizeof(uint64_t), "worker word ABI");
        memcpy(&result->value, &packet->output.word, sizeof(uint64_t));
    }
    opal_work_drop(frame);
    if (stop) return OPAL_ASYNC_CANCELLED;
    /* Infallible void has no take. Fallible void still owns the checked
     * two-word ABI, even when the failure field is null. */
    if (request->result_kind != OPAL_WORK_VOID) opal_async_publish(frame, result);
    else if (result->error || result->value) abort();
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_std_work_new(void (*entry)(void *), int32_t count,
                                 int32_t blocking, int32_t result_kind) {
    if (result_kind < OPAL_WORK_VALUE || result_kind > OPAL_WORK_CHECKED) abort();
    if (!entry || count < 0 || blocking < 0 || blocking > 1) abort();
    OpalAsyncTask *task = opal_async_new(sizeof(OpalWorkRequest) + (size_t)count * sizeof(char *), opal_work_step);
    OpalWorkRequest *request = opal_async_frame(task);
    OpalWorkPacket *packet = calloc(1, sizeof(*packet) + (size_t)count * sizeof(OpalWorkSlot));
    if (!packet) abort();
    packet->work.invoke = opal_work_invoke;
    packet->entry = entry;
    packet->count = count;
    request->packet = packet;
    request->blocking = blocking;
    request->result_kind = result_kind;
    request->poll.duration = 1;
    request->poll.drain_on_stop = 1;
    opal_async_pin_callable(task, (const void *)entry);
    opal_async_set_cold_drop(task, opal_work_drop);
    return task;
}

void opal_std_work_capture_word(OpalAsyncTask *task, int32_t index, uint64_t value) {
    OpalWorkRequest *request = opal_async_frame(task);
    if (index < 0 || index >= request->packet->count) abort();
    request->packet->inputs[index].word = value;
}

void opal_std_work_capture_text(OpalAsyncTask *task, int32_t index, char *text) {
    OpalWorkRequest *request = opal_async_frame(task);
    if (index < 0 || index >= request->packet->count || request->captures[index]) abort();
    opal_async_pin_string(task, text);
    request->captures[index] = opal_string_retain(text);
}
#endif
