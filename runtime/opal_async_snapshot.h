/* Copy scalar observations on the owning executor. Never follow packet data,
 * call formatting callbacks, retain frames or publish borrowed site addresses. */
#ifndef OPAL_ASYNC_SNAPSHOT_H
#define OPAL_ASYNC_SNAPSHOT_H
#include "opal_async_diagnostic_sink.h"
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
    const OpalChannelWait *first = channel->first;
    if (!channel->receiver_task || !first ||
        opal_channel_admission(first->endpoint, first->packet) != OPAL_CHANNEL_PENDING) return;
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
                         " created=%s admitted=%s %s", task->diagnostic_id,
                         task->owner ? task->owner->diagnostic_id : 0, task->last_turn,
                         task->construction_site ? task->construction_site : "runtime",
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
    if (task->resume == opal_group_step) {
        const OpalGroup *group = (const void *)task->frame;
        opal_snapshot_append(out, " owns=task-group active=%" PRId32 "/%" PRId32 " queued=%zu",
                             group->jobs.reserved, group->jobs.limit, group->queued);
    } else if (task->resume == opal_each_step) {
        const OpalEach *each = (const void *)task->frame;
        opal_snapshot_append(out, " owns=stream reserved=%" PRId32 "/%" PRId32 " pulling=%d",
                             each->reserved, each->limit, each->pull != NULL);
    }
    opal_snapshot_append(out, "\n");
}

/* One shared budget bounds the inventory even when each channel has many
 * writers. Follow registration tickets, never payloads or capture pointers. */
static void opal_snapshot_channels(OpalSnapshotBuffer *out, const OpalAsyncQueue *queue,
                                   OpalAsyncTask *root) {
    int remaining = OPAL_SNAPSHOT_TASKS;
    for (const OpalChannel *channel = opal_live_channels; channel; channel = channel->older) {
        if (out->truncated || !remaining--) {
            out->truncated = 1;
            return;
        }
        opal_snapshot_append(out, "Channel %" PRIu64 " creator=%" PRIu64
                             " buffered=%zu/%zu bytes=%zu/%zu senders=%zu",
                             channel->diagnostic_id, channel->creator, channel->count, channel->capacity,
                             channel->bytes, channel->byte_limit, channel->senders);
        uint64_t holder = 0;
        if (channel->snapshot_epoch == opal_channel_snapshot_epoch) holder = channel->snapshot_holder;
        else if (channel->receiver_task) {
            OpalAsyncTask *task = root;
            for (int i = 0; task && i < OPAL_SNAPSHOT_TASKS; ++i) {
                if (task->diagnostic_id == channel->receiver_task && task->state == OPAL_WAITING &&
                    task->last_turn == channel->receiver_turn) {
                    holder = task->diagnostic_id;
                    break;
                }
                task = opal_scope_next(root, task, 1);
            }
        }
        if (channel->receiver_closed) opal_snapshot_append(out, " receiver=closed");
        else if (holder) opal_snapshot_append(out, " receiver=task#%" PRIu64, holder);
        else opal_snapshot_append(out, " receiver=[unknown]");
        opal_snapshot_append(out, " waiters=");
        const char *separator = "";
        for (int sender = 0; sender <= 1; ++sender) {
            const OpalChannelWait *wait = sender ? channel->first : channel->reader;
            for (; wait; wait = wait->next) {
                if (out->truncated || !remaining--) {
                    out->truncated = 1;
                    return;
                }
                OpalAsyncRegistration *slot = opal_async_lookup(wait->queue, wait->ticket);
                if (wait->queue == queue && slot && slot->owner)
                    opal_snapshot_append(out, "%s%s#%" PRIu64, separator, sender ? "send" : "receive",
                                         slot->owner->diagnostic_id);
                else opal_snapshot_append(out, "%s[stale]", separator);
                separator = ",";
            }
        }
        opal_snapshot_append(out, "%s\n", *separator ? "" : "none");
    }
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
    if (queue->missing_count) opal_snapshot_append(&out, "pending missing replies=%zu\n", queue->missing_count);
    OpalAsyncTask *root = current;
    for (int i = 0; i < OPAL_SNAPSHOT_TASKS && root->owner; ++i) root = root->owner;
    OpalAsyncTask *task = root;
    for (int i = 0; i < OPAL_SNAPSHOT_TASKS && task && !out.truncated; ++i) {
        opal_snapshot_task(&out, task);
        task = opal_scope_next(root, task, 1);
    }
    /* Private timeout and shutdown alarms live in the heap, not the child
     * tree. Copy their owner IDs here while the heap still holds the alarm.
     * Do not sample the clock: inspection must not change deadline ordering. */
    size_t i = 0;
    for (; i < queue->timer_count && i < OPAL_SNAPSHOT_TASKS && !out.truncated; ++i) {
        const OpalAsyncTask *alarm = queue->timers[i];
        const OpalAsyncTimer *timer = (const void *)alarm->frame;
        const OpalAsyncTask *owner = timer->deadline_owner;
        const char *kind = alarm->resume == opal_timer_step ? "sleep" : "poll";
        if (owner) kind = owner->resume == opal_group_step ? "shutdown" : "timeout";
        else owner = alarm->owner;
        opal_snapshot_append(&out, "timer task=%" PRIu64 " owner=%" PRIu64 " deadline_ms=%" PRId64 " kind=%s\n",
                             alarm->diagnostic_id, owner ? owner->diagnostic_id : 0, timer->deadline, kind);
    }
    opal_snapshot_channels(&out, queue, root);
    if (task || root->owner || i < queue->timer_count || out.truncated)
        memcpy(text + out.length, marker, sizeof(marker));
}

/* This is the terminal invariant failure path, not a no-progress timeout.
 * Only the dependency walk can label a specific pair of tasks a cycle. */
static void opal_snapshot_stall(const OpalAsyncQueue *queue) {
#if defined(__linux__) || defined(__APPLE__)
    /* No return to user code: the invariant will abort even when the pipe is
     * full or disconnected. Leave SIGPIPE blocked through that abort. */
    sigset_t blocked;
    if (sigemptyset(&blocked) || sigaddset(&blocked, SIGPIPE) ||
        pthread_sigmask(SIG_BLOCK, &blocked, NULL)) return;
    static const char prefix[] = "Opalescent: async stall (no runnable tasks or pending event sources)\n";
    char text[OPAL_SNAPSHOT_BYTES];
    size_t start = sizeof(prefix) - 1;
    memcpy(text, prefix, start);
    opal_snapshot_format(text + start, sizeof(text) - start, queue, queue->diagnostic_root);
    (void)opal_diagnostic_try_write(STDERR_FILENO, text, strlen(text));
#else
    (void)queue;
#endif
}

/* A paused writer must never strand the reader behind a lock or an odd
 * sequence counter. Each party owns one exclusive slot; one atomic exchange
 * trades it for the middle slot. Only the writer publishes the fresh bit.
 * Acquiring an index also acquires all prior writes to that slot. */
#if OPAL_WINDOWS
#include <windows.h>
typedef volatile LONG OpalSnapshotIndex;
#define OPAL_SNAPSHOT_SWAP(slot, value) InterlockedExchange(slot, value)
#define OPAL_SNAPSHOT_LOAD(slot) InterlockedCompareExchange(slot, 0, 0)
#else
#include <stdatomic.h>
_Static_assert(ATOMIC_INT_LOCK_FREE == 2, "watchdog requires lock-free exchange");
typedef atomic_int OpalSnapshotIndex;
#define OPAL_SNAPSHOT_SWAP(slot, value) atomic_exchange(slot, value)
#define OPAL_SNAPSHOT_LOAD(slot) atomic_load(slot)
#endif

enum { OPAL_SNAPSHOT_FRESH = 4 };
struct OpalAsyncWatchdog {
    char slots[3][OPAL_SNAPSHOT_BYTES];
    int writer, reader;
    OpalSnapshotIndex middle;
};

OpalAsyncWatchdog *opal_async_watchdog_new(void) {
    OpalAsyncWatchdog *watch = calloc(1, sizeof(*watch));
    if (watch) {
        watch->writer = 1;
        watch->reader = 2;
#if !OPAL_WINDOWS
        atomic_init(&watch->middle, 0);
#endif
    }
    return watch;
}

void opal_async_set_watchdog(OpalAsyncWatchdog *watch) {
    if (opal_running_queue) abort();
    opal_watchdog = watch;
}

void opal_async_watchdog_free(OpalAsyncWatchdog *watch) {
    if (watch && watch == opal_watchdog) abort();
    free(watch);
}

static void opal_watchdog_publish(const OpalAsyncQueue *queue, OpalAsyncTask *task) {
    OpalAsyncWatchdog *watch = opal_watchdog;
    opal_snapshot_format(watch->slots[watch->writer], OPAL_SNAPSHOT_BYTES, queue, task);
    int prior = OPAL_SNAPSHOT_SWAP(&watch->middle, watch->writer | OPAL_SNAPSHOT_FRESH);
    watch->writer = prior & ~OPAL_SNAPSHOT_FRESH;
}

int opal_async_watchdog_read(OpalAsyncWatchdog *watch, char *text, size_t capacity) {
    static const char stale[] = "[stale] ";
    _Static_assert(OPAL_SNAPSHOT_BYTES + sizeof(stale) <= OPAL_WATCHDOG_BYTES, "watchdog buffer");
    if (!watch || !text || capacity < OPAL_WATCHDOG_BYTES) abort();
    int fresh = OPAL_SNAPSHOT_LOAD(&watch->middle) & OPAL_SNAPSHOT_FRESH;
    if (fresh) {
        int prior = OPAL_SNAPSHOT_SWAP(&watch->middle, watch->reader);
        watch->reader = prior & ~OPAL_SNAPSHOT_FRESH;
    } else {
        memcpy(text, stale, sizeof(stale) - 1);
        text += sizeof(stale) - 1;
    }
    const char *snapshot = watch->slots[watch->reader];
    memcpy(text, snapshot, strlen(snapshot) + 1);
    return fresh != 0;
}
#undef OPAL_SNAPSHOT_LOAD
#undef OPAL_SNAPSHOT_SWAP

#ifdef OPAL_ERROR_MAX_SUPPRESSED
/* Store only a frozen rendering. A fresh string for each inspection keeps
 * the nominal allocation out of the string registry, including after join. */
void *opal_async_async_snapshot(void) {
    char *text = opal_rc_alloc(OPAL_SNAPSHOT_BYTES, NULL);
    if (!text) opal_runtime_error("out of memory capturing async snapshot");
    opal_snapshot_format(text, OPAL_SNAPSHOT_BYTES, opal_running_queue, opal_current_task);
    if (!++opal_channel_snapshot_epoch) abort();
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
