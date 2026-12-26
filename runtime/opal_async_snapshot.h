/* Copy scalar observations on the owning executor. Never follow packet data,
 * call formatting callbacks, retain frames or publish borrowed site addresses. */
#ifndef OPAL_ASYNC_SNAPSHOT_H
#define OPAL_ASYNC_SNAPSHOT_H
#include <stdarg.h>
#include <inttypes.h>

enum { OPAL_SNAPSHOT_BYTES = 32768, OPAL_SNAPSHOT_TASKS = 128 };
typedef struct {
    char *text;
    size_t length, capacity;
    int truncated;
} OpalSnapshotBuffer;

static void opal_snapshot_append(OpalSnapshotBuffer *out, const char *format, ...) {
    if (out->truncated) return;
    size_t room = out->capacity - out->length;
    va_list args;
    va_start(args, format);
    int count = vsnprintf(out->text + out->length, room, format, args);
    va_end(args);
    /* Rewind the whole field on overflow, not just its last UTF-8 byte. */
    if (count < 0 || (size_t)count >= room) out->truncated = 1;
    else out->length += (size_t)count;
}

/* Follow actual join edges only. A sibling producer, an external wait or
 * an outstanding timer alone says nothing about who can drain this queue.
 * A timeout may break the dependency later; we describe it, never cancel. */
static void opal_snapshot_dependency(OpalSnapshotBuffer *out, const OpalAsyncTask *sender,
                                     const OpalChannel *channel) {
    if (!channel->receiver_task) return;
    const OpalAsyncTask *child = sender;
    for (int i = 0; i < OPAL_SNAPSHOT_TASKS; ++i) {
        const OpalAsyncTask *owner = child->waiter;
        if (!owner || owner->state != OPAL_WAITING || owner->child != child) return;
        if (owner->diagnostic_id == channel->receiver_task && owner->last_turn == channel->receiver_turn) {
            opal_snapshot_append(out, " — wait cycle: task %" PRIu64 " holds receiver and waits for task %" PRIu64
                                 "; drain the channel before awaiting the producer",
                                 owner->diagnostic_id, child->diagnostic_id);
            return;
        }
        child = owner;
    }
}

static void opal_snapshot_task(OpalSnapshotBuffer *out, const OpalAsyncTask *task) {
    const char *state = "cold";
    switch (task->state) {
        case OPAL_COLD: break;
        case OPAL_READY: state = "ready"; break;
        case OPAL_RUNNING: state = "running"; break;
        case OPAL_WAITING: state = "waiting"; break;
        case OPAL_COMPLETE: state = "complete"; break;
    }
    opal_snapshot_append(out, "Task %" PRIu64 " parent=%" PRIu64 " progress=%" PRIu64
                         " created=%s %s", task->diagnostic_id,
                         task->owner ? task->owner->diagnostic_id : 0, task->last_turn,
                         task->creation_site ? task->creation_site : "runtime", state);
    if (task->scoped_item) opal_snapshot_append(out, " owns=scoped-peer");
    if (task->state == OPAL_WAITING) {
        if (task->cancel_wait == opal_channel_cancel && task->registration.generation) {
            const OpalChannelWait *wait = (const void *)task->frame;
            const OpalChannel *channel = wait->endpoint->channel;
            opal_snapshot_append(out, " to %s on channel %" PRIu64 " (%zu/%zu) bytes=%zu/%zu",
                                 wait->endpoint->sender ? "send" : "receive", channel->diagnostic_id,
                                 channel->count, channel->capacity, channel->bytes, channel->byte_limit);
            if (wait->endpoint->sender) opal_snapshot_dependency(out, task, channel);
        } else if (task->cancel_wait == opal_group_cancel && task->registration.generation) {
            if (task->resume == opal_group_step) {
                opal_snapshot_append(out, " for group activity");
            } else {
                const OpalGroupRequest *request = (const void *)task->frame;
                opal_snapshot_append(out, " for group %s", request->work ? "capacity" : "completion");
            }
        } else if (task->child) {
            opal_snapshot_append(out, " for task %" PRIu64, task->child->diagnostic_id);
        } else if (task->resume == opal_timer_step) {
            opal_snapshot_append(out, " for timer");
        } else if (task->registration.generation) {
            opal_snapshot_append(out, " for external event");
        }
        if (task->wait_site) opal_snapshot_append(out, " at %s", task->wait_site);
    }
    opal_snapshot_append(out, "\n");
}

/* The walk has a fixed ancestor and descendant budget, even when inspecting
 * deeply recursive tasks. A cut-off root is explicitly marked incomplete. */
static inline void opal_snapshot_format(char *text, size_t capacity, const OpalAsyncQueue *queue,
                                        OpalAsyncTask *current) {
    static const char marker[] = "[truncated]\n";
    if (capacity <= sizeof(marker)) abort();
    OpalSnapshotBuffer out = { .text = text, .capacity = capacity - sizeof(marker) };
    if (!queue || !current) {
        snprintf(text, capacity, "[stale] no current async worker\n");
        return;
    }
    opal_snapshot_append(&out, "turn=%" PRIu64 " ready=%zu timers=%zu registrations=%zu busy_ms=%" PRIu64 "\n",
                         queue->turns, queue->ready_count, queue->timer_count,
                         queue->registrations.live, queue->busy_ms);
    OpalAsyncTask *root = current;
    for (int i = 0; i < OPAL_SNAPSHOT_TASKS && root->owner; ++i) root = root->owner;
    OpalAsyncTask *task = root;
    for (int i = 0; i < OPAL_SNAPSHOT_TASKS && task && !out.truncated; ++i) {
        opal_snapshot_task(&out, task);
        task = opal_scope_next(root, task, 1);
    }
    if (task || root->owner || out.truncated) memcpy(text + out.length, marker, sizeof(marker));
}

#ifdef OPAL_ERROR_MAX_SUPPRESSED
/* Store only a frozen rendering. A fresh string for each inspection keeps
 * the nominal allocation out of the string registry, including after join. */
void *opal_async_async_snapshot(void) {
    char *text = opal_rc_alloc(OPAL_SNAPSHOT_BYTES, NULL);
    if (!text) opal_runtime_error("out of memory capturing async snapshot");
    opal_snapshot_format(text, OPAL_SNAPSHOT_BYTES, opal_running_queue, opal_current_task);
    return text;
}

char *opal_async_format_async_snapshot(const char *snapshot) {
    size_t bytes = strlen(snapshot) + 1;
    char *copy = opal_string_alloc(bytes);
    if (!copy) opal_runtime_error("out of memory formatting async snapshot");
    memcpy(copy, snapshot, bytes);
    return copy;
}
#endif
#endif
