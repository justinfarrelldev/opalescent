/* Local executor ABI. Only the owning thread can inspect a frame. Ready links
 * are non-owning: lifetime belongs to the root or its structured owner. */
#include "opal_portability.h"
#include "opal_module_pin.h"
#include "opal_async_observer.h"
#ifdef OPAL_WORK_DOMAINS
#include "opal_work_pool.h"
#endif
#ifdef OPAL_PROCESS_DOMAINS
#include "opal_isolated.h"
#include "opal_isolated_posix.h"
static OPAL_THREAD_LOCAL OpalIsolatedChild *opal_process_active_child;
#endif
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <stddef.h>
#include <string.h>
/* Mirrors the two-pointer void error ABI. The embedded runtime already
 * defines FsVoidResult; including its public header would redefine it. */
typedef struct { void *value; const char *error; } OpalAsyncVoidResult;

/* Count turns, not instructions. Direct yields and immediately completed
 * child observations both go through the same dispatch budget. */
enum { OPAL_READY_BUDGET = 32, OPAL_TIMER_BATCH = 32 };

typedef int32_t (*OpalAsyncResume)(void *frame);
enum { OPAL_ASYNC_DONE, OPAL_ASYNC_YIELD, OPAL_ASYNC_WAIT, OPAL_ASYNC_TIMER, OPAL_ASYNC_OUTPUT_WAIT, OPAL_ASYNC_CANCELLED, OPAL_ASYNC_MAP_WAIT, OPAL_ASYNC_CHANNEL_WAIT, OPAL_ASYNC_GROUP_WAIT, OPAL_ASYNC_IO_WAIT };
typedef enum { OPAL_COLD, OPAL_READY, OPAL_RUNNING, OPAL_WAITING, OPAL_COMPLETE } OpalAsyncState;
typedef struct OpalAsyncTask OpalAsyncTask;
typedef struct OpalAsyncQueue OpalAsyncQueue;
/* The only identity a provider may retain. The owner resolves it after
 * delivery. Never send an address into the frame or the resizable table. */
typedef struct { size_t index; uint64_t generation; } OpalAsyncTicket;
typedef enum { OPAL_EVENT_PENDING, OPAL_EVENT_COMPLETED, OPAL_EVENT_CANCELLED } OpalAsyncDecision;
typedef struct {
    OpalAsyncTask *owner;
    uint64_t generation;
    size_t next_free;
    OpalAsyncDecision decision;
} OpalAsyncRegistration;

typedef struct {
    OpalAsyncRegistration *slots;
    size_t capacity, live, free_head;
} OpalAsyncRegistry;

/* Allocate only on exceptional paths. Copy identities before releasing
 * the child frame, its string registry entries or its code provider. */
typedef struct {
    size_t count, omitted, children;
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    char *names[OPAL_ERROR_MAX_SUPPRESSED];
    uint64_t order[OPAL_ERROR_MAX_SUPPRESSED];
#else
    char names[8][192];
    uint64_t order[8];
#endif
} OpalAsyncSuppressed;

typedef struct OpalAsyncProvider {
    struct OpalAsyncProvider *next;
    void *module;
} OpalAsyncProvider;

struct OpalAsyncTask {
    OpalAsyncTicket registration;
    OpalAsyncProvider *providers;
    OpalAsyncSuppressed *suppressed;
    OpalAsyncQueue *wait_queue;
    void (*cancel_wait)(OpalAsyncQueue *, OpalAsyncTask *);
    OpalAsyncTask *next;
    OpalAsyncTask *waiter; /* Non-owning back edge, cleared before wakeup. */
    OpalAsyncTask *child; /* Current observation, not the ownership list. */
    OpalAsyncTask *owner, *first_child, *last_child;
    OpalAsyncTask *previous_sibling, *next_sibling;
    void *result;
    /* Only the dispatch owner releases this loan, after subtree completion. */
    void *scoped_item;
    unsigned storage_job : 1;
    uint64_t test_failure;
    /* Admission order survives unlinking; disposal may recursively visit
     * a collection while reporting on behalf of one joined child. */
    uint64_t admission, admitted, reporting;
    /* Borrowed only during a synchronous typed visitor, never across a poll. */
    char **unread_failure;
    /* Keep provider versions alive even if replaced before first poll. */
    void *resume_module, *drop_module;
    OpalAsyncResume resume;
    /* A consumed capability can become externally visible at admission,
     * before the queued task has registered a wait. */
    void (*stop_before_dispatch)(void *);
    /* Owner-side notification only: never disarm a join or run user code. */
    void (*notify_worker_stop)(void *);
    void (*drop_captures)(void *);
    void (*dispose_result)(void *);
    /* Site strings are borrowed from the generating frame's pinned image.
     * The transferred failure, unlike the sites, is an owned share. */
    const char *supervision_site, *wait_site, *origin;
    /* Borrow the admission label from the still-live owner's pinned image. */
    const char *creation_site; /* Membership registration, used by leak reports. */
    const char *construction_site; /* Immutable, even if failure changes origin. */
    uint64_t diagnostic_id, last_turn;
    char *supervised_error;
    size_t error_offset;
    int supervised_void;
    int batch_fallible; /* Physical packet layout, not the group's error union. */
    int joining;
    OpalAsyncState state;
    int stop_requested;
    int explicit_cancel; /* The owner still observes declared failures. */
    int helper_unwinding;
    uint32_t shield_depth;
    int activated;
    int cancelled;
    enum { OPAL_NO_STREAM, OPAL_STREAM_ACTIVE, OPAL_STREAM_EOF, OPAL_STREAM_JOINING } stream_producer;
    struct OpalChannel *stream_source; /* Borrowed from the enclosing receiver until join. */
    /* Borrow the earliest enclosing alarm. The wrapper joins this entire
     * subtree before retiring its alarm, never the other way around. */
    OpalAsyncTask *deadline_owner;
    int64_t expires_at;
    /* Zeroed, suitably aligned storage; no pointers into the resumer's stack. */
    max_align_t frame[];
};
enum { OPAL_DIAGNOSTIC_CAPACITY = 8 };

struct OpalAsyncQueue {
    OpalAsyncTask *head;
    OpalAsyncTask *tail;
    OpalAsyncTask *missing_head, *missing_tail;
    size_t missing_count;
    OpalAsyncTask *diagnostic_root; /* Borrowed for the synchronous drive. */
    OpalAsyncRegistry registrations;
    OpalAsyncSuppressed *choice_diagnostics;
    OpalAsyncTask **timers;
    size_t timer_count, timer_capacity, service_alarms;
    /* Borrowed only during dispatch, from a still-attached ancestor. */
    OpalAsyncTask *service_owner;
    int64_t service_deadline;
    uint64_t next_order;
    uint64_t replay_seed, slow_turns, turns, busy_ms;
    size_t ready_count;
    unsigned ready_budget, timer_batch;
    int64_t slow_ms, longest_ms;
    int virtual_time, shutdown_subscribed;
#if defined(OPAL_PROCESS_DOMAINS) && OPAL_ISOLATED_POSIX
    bool process_stop_latched;
#endif
    int64_t virtual_ms;
    struct OpalIoSet *io;
    struct OpalOutputService *output;
    struct OpalHttpPool *http;
    void (*finish_http)(struct OpalHttpPool *);
#ifdef OPAL_ASYNC_OUTPUT
    struct {
        uint64_t generation, dropped;
        size_t first, count;
        char lines[OPAL_DIAGNOSTIC_CAPACITY][OPAL_DIAGNOSTIC_BUFFER_CAP + 1];
    } diagnostics;
#endif
};

static OPAL_THREAD_LOCAL OpalAsyncQueue *opal_running_queue;
#ifdef OPAL_ASYNC_OUTPUT
static int opal_output_barrier(void);
void opal_async_diagnostic_string(const char *value);
static void opal_output_park(OpalAsyncQueue *, OpalAsyncTask *);
static void opal_output_poll(OpalAsyncQueue *, int64_t);
static void opal_output_trace_poll(OpalAsyncQueue *);
static int opal_output_pending(OpalAsyncQueue *);
static void opal_output_finish(OpalAsyncQueue *);
#else
/* Standalone scheduler tests link no console backend. */
#define opal_output_pending(q) 0
#define opal_output_poll(q, timeout) ((void)0)
#define opal_output_finish(q) ((void)0)
#define opal_output_park(q, task) abort()
#endif

/* Tickets stay on their originating executor. Do not reset the generation
 * when an invocation ends and releases the entire table. */
static OPAL_THREAD_LOCAL uint64_t opal_registration_generation;
static OPAL_THREAD_LOCAL OpalLeakObserver opal_leak_observer;
static OPAL_THREAD_LOCAL void *opal_leak_context;
static OPAL_THREAD_LOCAL uint64_t opal_task_serial;

void opal_std_async_set_leak_observer(OpalLeakObserver observer, void *context) {
    opal_leak_observer = observer;
    opal_leak_context = context;
}

void opal_std_async_creation_site(OpalAsyncTask *child, const char *site) {
    if (!child || child->state != OPAL_COLD || !site) abort();
    child->creation_site = site;
}

static void opal_async_leak(const char *kind, const OpalAsyncTask *owner, const char *site) {
    if (opal_leak_observer)
        opal_leak_observer(kind, owner->diagnostic_id, site ? site : "<runtime>", opal_leak_context);
    abort();
}

/* An adapter can register on behalf of its current await, or be a leaf
 * (timer/output) with only the admission site inherited from its owner.
 * Neither label can change while the ticket keeps the task parked. */
static void opal_registration_leak(const OpalAsyncTask *task) {
    opal_async_leak("registration", task, task->wait_site ? task->wait_site : task->creation_site);
}

static OpalAsyncTicket opal_async_arm(OpalAsyncQueue *q, OpalAsyncTask *task) {
    OpalAsyncRegistry *r = &q->registrations;
    if (task->state != OPAL_RUNNING || task->registration.generation) abort();
    if (r->live == r->capacity) {
        if (r->capacity > SIZE_MAX / sizeof(*r->slots) / 2) abort();
        size_t size = r->capacity ? r->capacity * 2 : 16;
        r->slots = realloc(r->slots, size * sizeof(*r->slots));
        if (!r->slots) abort();
        r->free_head = r->capacity;
        for (size_t i = r->capacity; i < size; ++i) {
            OpalAsyncRegistration empty = {0};
            empty.next_free = i + 1;
            r->slots[i] = empty;
        }
        r->capacity = size;
    }
    if (opal_registration_generation == UINT64_MAX) abort();
    OpalAsyncTicket token = {r->free_head, ++opal_registration_generation};
    OpalAsyncRegistration *slot = &r->slots[token.index];
    r->free_head = slot->next_free;
    ++r->live;
    slot->owner = task;
    slot->generation = token.generation;
    slot->decision = OPAL_EVENT_PENDING;
    task->wait_queue = q;
    task->registration = token;
    task->state = OPAL_WAITING;
    return token;
}

static OpalAsyncRegistration *opal_async_lookup(OpalAsyncQueue *q, OpalAsyncTicket token) {
    if (!token.generation || token.index >= q->registrations.capacity) return NULL;
    OpalAsyncRegistration *slot = &q->registrations.slots[token.index];
    return slot->generation == token.generation && slot->owner ? slot : NULL;
}

/* Deciding and detaching are distinct. A cancelled in-flight request still
 * owns its frame until the provider confirms disarm or returns its packet. */
static int opal_async_decide(OpalAsyncQueue *q, OpalAsyncTicket token, OpalAsyncDecision decision) {
    OpalAsyncRegistration *slot = opal_async_lookup(q, token);
    if (!slot || slot->decision != OPAL_EVENT_PENDING || decision == OPAL_EVENT_PENDING) return 0;
    slot->decision = decision;
    return 1;
}

static OpalAsyncTask *opal_async_drain_ticket(OpalAsyncQueue *q, OpalAsyncTicket token) {
    OpalAsyncRegistration *slot = opal_async_lookup(q, token);
    if (!slot || slot->decision == OPAL_EVENT_PENDING) return NULL;
    OpalAsyncTask *task = slot->owner;
    if (task->state != OPAL_WAITING || task->registration.generation != token.generation) abort();
    task->wait_queue = NULL;
    task->cancel_wait = NULL;
    task->registration.generation = 0;
    slot->owner = NULL;
    slot->next_free = q->registrations.free_head;
    q->registrations.free_head = token.index;
    --q->registrations.live;
    return task;
}

OpalAsyncTask *opal_async_new(uint64_t bytes, OpalAsyncResume resume) {
    if (bytes > SIZE_MAX - sizeof(OpalAsyncTask)) abort();
    OpalAsyncTask *task = calloc(1, sizeof(*task) + (size_t)bytes);
    if (!task) {
        fputs("Opalescent: cannot allocate async frame\n", stderr);
        abort();
    }
    if (opal_task_serial == UINT64_MAX) abort();
    task->diagnostic_id = ++opal_task_serial;
    task->resume_module = opal_pin_address((uintptr_t)resume);
    task->resume = resume;
    return task;
}

/* A named yield operation completes on its first turn. Its waiter has
 * already suspended and will be appended to the tail, never resumed inline. */
static int32_t opal_async_yield_resume(void *frame) {
    OpalAsyncTask *task = (OpalAsyncTask *)((unsigned char *)frame - offsetof(OpalAsyncTask, frame));
    return task->stop_requested ? OPAL_ASYNC_CANCELLED : OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_yield_now(void) {
    return opal_async_new(1, opal_async_yield_resume);
}

void *opal_async_frame(OpalAsyncTask *task) {
    return task->frame;
}

static OpalAsyncTask *opal_async_owner(void *frame) {
    return (OpalAsyncTask *)((unsigned char *)frame - offsetof(OpalAsyncTask, frame));
}

/* Before first dispatch the frame's argument prefix owns its captures.
 * On dispatch, generated parameter bindings assume that responsibility. */
void opal_async_set_cold_drop(OpalAsyncTask *task, void (*drop)(void *)) {
    if (task->state != OPAL_COLD || task->drop_captures || !drop) abort();
    task->drop_module = opal_pin_address((uintptr_t)drop);
    task->drop_captures = drop;
}

/* Consume one loader reference. Repeated results from the same provider
 * must not retain a history of pins proportional to the number of awaits. */
static void opal_async_adopt_provider(OpalAsyncTask *task, void *module) {
    if (!module) return;
    if (module == task->resume_module || module == task->drop_module) {
        opal_unpin_address(module);
        return;
    }
    for (OpalAsyncProvider *it = task->providers; it; it = it->next) {
        if (it->module == module) {
            opal_unpin_address(module);
            return;
        }
    }
    OpalAsyncProvider *pin = malloc(sizeof(*pin));
    if (!pin) abort();
    pin->module = module;
    pin->next = task->providers;
    task->providers = pin;
}

/* Function parameters are erased pointers. Preserve their independent
 * providers even when both generated frame functions live in the host. */
void opal_async_pin_callable(OpalAsyncTask *task, const void *address) {
    if (task->state != OPAL_COLD || !address) abort();
    opal_async_adopt_provider(task, opal_pin_address((uintptr_t)address));
}

/* Record construction separately from ownership admission and the live
 * wait. Forwarding factories preserve the innermost label; an actual
 * failing application body can still replace it with its precise origin. */
void opal_std_async_constructed(OpalAsyncTask *task, const char *site) {
    if (!task || task->state != OPAL_COLD) abort();
    if (!task->construction_site) {
        opal_async_pin_callable(task, site);
        task->construction_site = site;
        if (!task->origin) task->origin = site;
    }
}

/* Managed text already has a retained share. Static text has no RC header;
 * preserve its image independently of the callee and any cleanup function. */
void opal_async_pin_string(OpalAsyncTask *task, const char *text) {
    if (task->state != OPAL_COLD) abort();
    opal_async_adopt_provider(task, opal_pin_string_image(text));
}

/* A transferred prefix belongs to the destination even when the report
 * overflowed. Release only the still-owned suffix of the source. */
static void opal_notes_retire(OpalAsyncSuppressed *notes, size_t moved) {
    if (!notes) return;
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    for (size_t i = moved; i < notes->count; ++i) opal_string_release(notes->names[i]);
#else
    (void)moved;
#endif
    free(notes);
}

static void opal_async_drop_notes(OpalAsyncTask *task) {
    opal_notes_retire(task->suppressed, 0);
    task->suppressed = NULL;
}

static void opal_async_free_frame(OpalAsyncTask *task) {
    if (task->owner || task->first_child || task->last_child || task->registration.generation || task->supervised_error) abort();
    while (task->providers) {
        OpalAsyncProvider *pin = task->providers;
        task->providers = pin->next;
        opal_unpin_address(pin->module);
        free(pin);
    }
    opal_unpin_address(task->drop_module);
    opal_unpin_address(task->resume_module);
    opal_async_drop_notes(task);
    free(task);
}

/* Before activation only the capture prefix is initialized. Clear its
 * registration before destruction, keeping the provider pinned throughout. */
static void opal_async_drop_prefix(OpalAsyncTask *task) {
    if (task->activated) abort();
    void (*drop)(void *) = task->drop_captures;
    task->drop_captures = NULL;
    if (drop) drop(task->frame);
}

void opal_async_drop_cold(OpalAsyncTask *task) {
    if (!task) return; /* The slot was moved on this path. */
    if (task->state != OPAL_COLD || task->waiter || task->child) abort();
    opal_async_drop_prefix(task);
    opal_async_free_frame(task);
}

/* Requests flow down ownership edges; the owner observes them only at
 * generated safe points. Never convert cancellation into an application
 * error or inspect an uninitialized application packet. */
static OPAL_THREAD_LOCAL OpalAsyncTask *opal_current_task;

static int32_t opal_group_step(void *);
static int opal_group_closing(OpalAsyncTask *);
#include "opal_async_scope.h"

#if defined(OPAL_PROCESS_DOMAINS) && OPAL_ISOLATED_POSIX
static bool opal_async_process_stop_pending(const OpalAsyncQueue *queue) {
    return opal_process_active_child && (!queue || !queue->process_stop_latched);
}

static int opal_async_process_stop_fd(const OpalAsyncQueue *queue) {
    return queue->diagnostic_root && opal_async_process_stop_pending(queue) ? OPAL_ISOLATED_CHILD_DATA : -1;
}

static void opal_async_latch_process_stop(OpalAsyncQueue *queue, OpalAsyncTask *task) {
    if (queue && queue->diagnostic_root) {
        /* EOF stays readable through shielded cleanup. Withdraw interest
         * before the owner walk can make a continuation ready. */
        queue->process_stop_latched = true;
        task = queue->diagnostic_root;
    }
    opal_async_request_stop(task);
}
#else
#define opal_async_process_stop_fd(queue) (-1)
#endif

static int64_t opal_queue_now(OpalAsyncQueue *queue);
static void opal_deadline_poll_at(OpalAsyncTask *task, int64_t now);
static void opal_deadline_poll(OpalAsyncTask *task);
static void opal_group_track(OpalAsyncQueue *, OpalAsyncTask *, uint64_t);
static void opal_group_poll_at(OpalAsyncQueue *, OpalAsyncTask *, int64_t, int);

/* Distinguish non-suspending polls from resumption checks in traces. */
int32_t opal_async_loop_stop(void) {
    if (!opal_current_task || opal_current_task->state != OPAL_RUNNING) abort();
    OpalAsyncTask *task = opal_current_task;
    OpalAsyncQueue *queue = opal_running_queue;
#ifdef OPAL_WORK_DOMAINS
    if (opal_work_stopping()) task->stop_requested = 1;
#endif
#if defined(OPAL_PROCESS_DOMAINS) && OPAL_ISOLATED_POSIX
    if (!task->stop_requested && opal_async_process_stop_pending(queue) &&
        opal_isolated_child_stopping(opal_process_active_child))
        opal_async_latch_process_stop(queue, task);
#endif
    /* Snapshot eligibility before either expiry sets the leaf's stop bit.
     * The running leaf keeps both ancestor alarms alive until this poll
     * returns. A tie gives the enclosing timeout its ordinary priority. */
    int timed = !task->shield_depth && !task->stop_requested && task->deadline_owner;
    if (queue && queue->service_owner) {
        /* A clock tick between independent reads could otherwise make
         * only the later deadline appear due at this checkpoint. */
        opal_group_poll_at(queue, task, opal_queue_now(queue), timed);
    } else if (timed) opal_deadline_poll(task);
    return !task->shield_depth && task->stop_requested;
}

/* A direct cancel joins a started task without withdrawing its checked
 * failure channel. Inherited cancellation still wins over that observation. */
void opal_async_request_cancel(OpalAsyncTask *task) {
    if (!opal_current_task || task->owner != opal_current_task) abort();
    if (!task->stop_requested) task->explicit_cancel = 1;
    opal_async_request_stop(task);
}

/* Only a real cleanup failure may take this path. Keep the typed
 * packet for supervision or cancel_operation while its owner is still live. */
int32_t opal_async_cleanup_stop(void) {
    if (!opal_async_loop_stop()) return 0;
    OpalAsyncTask *task = opal_current_task;
    return !task->explicit_cancel || !task->owner || task->owner->stop_requested;
}

/* A synchronous body can also be called outside a scheduler. A stopped
 * helper returns an unused ABI placeholder after lexical cleanup; only the
 * owning async boundary consumes the separate unwind indication. */
int32_t opal_async_helper_poll(void) {
    if (!opal_current_task || !opal_async_loop_stop()) return 0;
    opal_current_task->helper_unwinding = 1;
    return 1;
}

int32_t opal_async_helper_stopped(void) {
    return opal_current_task && !opal_current_task->shield_depth && opal_current_task->helper_unwinding;
}

int32_t opal_async_take_helper_stop(void) {
    if (!opal_async_helper_stopped()) return 0;
    opal_current_task->helper_unwinding = 0;
    return 1;
}

int32_t opal_async_cancel_requested(void) {
    return opal_async_loop_stop();
}

/* The child may already be detached and successfully published when its
 * parent is stopped. That result is owned, not a cancelled-child packet. */
int32_t opal_async_stop_after_wait(void) {
    return opal_async_cancel_requested();
}

typedef enum { OPAL_CHILD_NOTE, OPAL_CLEANUP_NOTE, OPAL_DISPLACED_CLOSE } OpalNoteKind;

static OpalAsyncSuppressed *opal_async_notes_for(OpalAsyncTask *task) {
    if (!task->suppressed) {
        task->suppressed = calloc(1, sizeof(*task->suppressed));
        if (!task->suppressed) abort();
    }
    return task->suppressed;
}

static void opal_notes_add_omitted(OpalAsyncSuppressed *notes, size_t count) {
    notes->omitted = count > SIZE_MAX - notes->omitted ? SIZE_MAX : notes->omitted + count;
}

/* Completion notifications run outside task dispatch. Always name the task
 * that owns the report, never borrow an unrelated current task. */
static void opal_async_stage_note(OpalAsyncTask *task, const char *error, OpalNoteKind kind) {
    int cleanup = kind != OPAL_CHILD_NOTE;
    if (!task || !error) abort();
    /* Stage on the disposing task. Its owner might not observe this result
     * until much later, and may recover the error without propagating it. */
    OpalAsyncSuppressed *notes = opal_async_notes_for(task);
    /* Settled items can outlive their parent packet and be drained after
     * later siblings. Stable insertion preserves each child's input order,
     * moves cleanup behind all children and evicts only the last report. */
    size_t capacity = sizeof(notes->names) / sizeof(notes->names[0]);
    /* A first close failure displaced by cancellation predates all later
     * closes but still follows every genuine child failure. */
    size_t index = kind == OPAL_CLEANUP_NOTE ? notes->count : notes->children;
    while (!cleanup && index && notes->order[index - 1] > task->reporting) --index;
    if (notes->count == capacity) {
        opal_notes_add_omitted(notes, 1);
        if (index == capacity) return;
        if (notes->children == capacity) --notes->children;
        --notes->count;
#ifdef OPAL_ERROR_MAX_SUPPRESSED
        opal_string_release(notes->names[notes->count]);
#endif
    }
    if (index < notes->count) {
        memmove(&notes->names[index + 1], &notes->names[index],
            (notes->count - index) * sizeof(notes->names[0]));
        memmove(&notes->order[index + 1], &notes->order[index],
            (notes->count - index) * sizeof(notes->order[0]));
    }
    notes->order[index] = task->reporting;
    ++notes->count;
    if (!cleanup) ++notes->children;
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    OpalErrorMeta *metadata = NULL;
    char *copy = opal_error_clone_identity(error, &metadata);
    if (!copy) abort();
    notes->names[index] = copy;
#else
    char *slot = notes->names[index];
    snprintf(slot, sizeof(notes->names[0]), "%s", error);
#endif
}

void opal_async_suppress(const char *error) {
    opal_async_stage_note(opal_current_task, error, OPAL_CHILD_NOTE);
}

#ifdef OPAL_ERROR_MAX_SUPPRESSED
/* Only an actual failure packet is checked on explicit cancellation.
 * Packetless descendant notes still belong to the cancellation report. */
void opal_async_unread(const char *error) {
    char **slot = opal_current_task->unread_failure;
    if (!slot) {
        opal_async_suppress(error);
        return;
    }
    OpalErrorMeta *meta = NULL;
    char *owned = opal_error_clone_identity(error, &meta);
    if (!owned) abort();
    if (*slot) opal_error_suppress_owned(*slot, owned);
    else *slot = owned;
}

void opal_async_suppress_cleanup(const char *error) {
    opal_async_stage_note(opal_current_task, error, OPAL_CLEANUP_NOTE);
}

/* Consume a failed nonterminal accumulator when a stop wins the race. */
void opal_async_cancel_cleanup(char *error) {
    size_t omitted = opal_error_report_cleanup(error, opal_async_suppress_cleanup);
    if (omitted) opal_notes_add_omitted(opal_async_notes_for(opal_current_task), omitted);
    opal_string_release(error);
}

/* Called on the typed application return edge after all children have
 * joined. Never mutate a shared, literal or already published identity. */
char *opal_async_finish_error(char *primary) {
    OpalAsyncTask *task = opal_current_task;
    if (!task || opal_scope_unjoined_start(task)) abort();
    OpalAsyncSuppressed *notes = task->suppressed;
    if (!primary) return NULL;
    if (!notes) {
        opal_error_commit_cleanup(primary);
        return primary;
    }
    /* A pending accumulator already owns a private identity. Cloning it
     * would lose its unpublished siblings. Attach the joined children first
     * so that they also take precedence at the suppression limit. */
    OpalErrorMeta *meta = opal_error_find_meta(primary);
    char *owned = primary;
    if (!meta || !meta->pending) {
        owned = opal_error_clone_identity(primary, &meta);
        if (!owned) abort();
        opal_string_release(primary);
    }
    for (size_t i = 0; i < notes->count; ++i)
        opal_error_suppress_owned(owned, notes->names[i]);
    notes->count = 0; /* Each share was transferred or dropped at the bound. */
    if (notes->omitted) meta->truncation.suppressed_count = 1;
    opal_async_drop_notes(task);
    opal_error_commit_cleanup(owned);
    return owned;
}
#endif

int32_t opal_async_child_cancelled(OpalAsyncTask *task) {
    if (task->state != OPAL_COMPLETE) abort();
    return task->cancelled;
}

void opal_async_wait(void *frame, OpalAsyncTask *child) {
    OpalAsyncTask *parent = opal_async_owner(frame);
    if (parent->state != OPAL_RUNNING || parent->child || child->waiter) abort();
    if (child->state == OPAL_COLD) opal_scope_attach(parent, child);
    else if (child->owner != parent ||
             (parent->shield_depth && !opal_lexical_join(child))) abort();
    parent->child = child;
    child->waiter = parent;
    if (parent->stop_requested && !parent->shield_depth) opal_async_request_stop(child);
}

void opal_async_publish(void *frame, void *result) {
    OpalAsyncTask *owner = opal_async_owner(frame);
    if (owner->state != OPAL_RUNNING || owner->result) abort();
    owner->result = result;
}

/* Test aborts have no application packet. The resumer must inspect this
 * separate channel before attempting to read a result, including void. */
void opal_async_publish_abort(void *frame, uint64_t failure) {
    OpalAsyncTask *owner = opal_async_owner(frame);
    if (!failure || owner->state != OPAL_RUNNING || owner->result) abort();
    owner->test_failure = failure;
}

void *opal_async_take(OpalAsyncTask *task) {
    if (task->state != OPAL_COMPLETE || !task->result) abort();
    /* A returned literal, nested field or error identity may be backed by
     * the child module or by one of its own completed calls. Transfer these
     * references with the packet, without keeping any child frame alive. */
    if (opal_current_task) {
        opal_async_adopt_provider(opal_current_task, task->resume_module);
        task->resume_module = NULL;
        opal_async_adopt_provider(opal_current_task, task->drop_module);
        task->drop_module = NULL;
        while (task->providers) {
            OpalAsyncProvider *pin = task->providers;
            task->providers = pin->next;
            opal_async_adopt_provider(opal_current_task, pin->module);
            free(pin);
        }
    }
    void *value = task->result;
    task->result = NULL;
    return value;
}

/* Only the typed observer knows the sentinel offset. Never read the
 * unused success prefix of a failure, or mutate a shared error identity. */
void *opal_std_async_take_checked(OpalAsyncTask *task, uint64_t offset) {
    void *packet = opal_async_take(task);
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    char *error;
    unsigned char *field = (unsigned char *)packet + offset;
    memcpy(&error, field, sizeof(error));
    if (error) {
        error = opal_std_error_observed(error, task->origin);
        memcpy(field, &error, sizeof(error));
    }
#else
    (void)offset;
#endif
    return packet;
}

/* A wrapper forwarding a checked failure must forward the source as well.
 * Take transfers the image pins before the joined child is released. */
static void *opal_async_take_forwarded(OpalAsyncTask *job, int failed) {
    void *packet = opal_async_take(job);
    if (failed && job->origin) opal_current_task->origin = job->origin;
    return packet;
}

static void opal_async_schedule(OpalAsyncQueue *queue, OpalAsyncTask *task) {
    if (task->registration.generation) abort();
    if (task->state != OPAL_COLD && task->state != OPAL_RUNNING && task->state != OPAL_WAITING) abort();
    task->state = OPAL_READY;
    if (queue->tail) queue->tail->next = task;
    else queue->head = task;
    queue->tail = task;
    ++queue->ready_count;
}

/* Unlink before resumption so yielding the only task cannot form a cycle. */
static OpalAsyncTask *opal_async_take_ready(OpalAsyncQueue *queue) {
    OpalAsyncTask *task = queue->head;
    if (task->state != OPAL_READY) abort();
    queue->head = task->next;
    --queue->ready_count;
    if (!queue->head) queue->tail = NULL;
    task->next = NULL;
    task->state = OPAL_RUNNING;
    return task;
}

static void opal_deadline_decide(OpalAsyncQueue *, OpalAsyncTask *);
static void opal_deadline_fire(OpalAsyncTask *);
static void opal_group_alarm(OpalAsyncTask *);
static int32_t opal_deadline_step(void *);
static int32_t opal_batch_step(void *);
static void opal_batch_completed(OpalAsyncTask *);
static int32_t opal_map_step(void *);
static void opal_map_completed(OpalAsyncQueue *, OpalAsyncTask *);
static int32_t opal_each_step(void *);
static void opal_group_retire(void *);
static void opal_group_wake_all(void *);
static void opal_group_notify(OpalAsyncTask *);
static void opal_group_park(OpalAsyncQueue *, OpalAsyncTask *);
static void opal_each_completed(OpalAsyncQueue *, OpalAsyncTask *);

/* A broken terminal action may violate several invariants. Report live
 * owners before aborting for an unbalanced shield or a malformed result. */
static void opal_async_check_drained(OpalAsyncTask *task) {
    if (task->registration.generation) opal_registration_leak(task);
    const OpalAsyncTask *live = task->first_child ? task->first_child : task->child;
    if (live) opal_async_leak("child", task, live->creation_site);
    if (task->last_child || task->shield_depth) abort();
}

/* Clear both edges before making the continuation runnable. It may consume
 * and free the child as its very first operation. */
static void opal_async_complete(OpalAsyncQueue *queue, OpalAsyncTask *task) {
    opal_async_check_drained(task);
    task->state = OPAL_COMPLETE;
    opal_scope_decide(task);
    if (task->owner && (task->owner->resume == opal_each_step || task->owner->resume == opal_group_step)) {
        opal_each_completed(queue, task);
        return;
    }
    if (task->owner && task->owner->resume == opal_map_step) {
        opal_map_completed(queue, task);
        return;
    }
    /* An assertion is not a domain outcome. Interrupt the group even when
     * it is parked on an earlier member; disposal still follows input order. */
    if (task->owner && task->owner->resume == opal_batch_step)
        opal_batch_completed(task);
    OpalAsyncTask *parent = task->waiter;
    if (!parent) return;
    if (parent->child != task || parent->state != OPAL_WAITING) abort();
    if (parent->resume == opal_deadline_step) opal_deadline_decide(queue, parent);
    opal_scope_unlink(task);
    opal_async_schedule(queue, parent);
}

typedef struct {
    OpalAsyncVoidResult result;
    int32_t duration;
    int armed;
    int64_t deadline;
    uint64_t order;
    size_t heap_index;
    OpalAsyncTask *deadline_owner; /* Borrowed while the alarm is armed. */
    int drain_on_stop; /* A worker may still own the packet until the next poll. */
} OpalAsyncTimer;

#include "opal_async_shutdown.h"

static int32_t opal_timer_step(void *data) {
    OpalAsyncTimer *timer = data;
    if (!timer->armed && opal_async_cancel_requested()) return OPAL_ASYNC_CANCELLED;
    if (timer->duration < 0) timer->result.error = "InvalidDurationError";
    else if (timer->duration && !timer->armed) return OPAL_ASYNC_TIMER;
    opal_async_publish(data, &timer->result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_sleep_ms(int32_t milliseconds) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalAsyncTimer), opal_timer_step);
    OpalAsyncTimer *timer = opal_async_frame(task);
    timer->duration = milliseconds;
    return task;
}

static int64_t opal_queue_now(OpalAsyncQueue *queue) {
    if (queue->virtual_time) return queue->virtual_ms;
    int64_t now;
    if (opal_monotonic_time_ms(&now) != 0) abort();
    return now;
}

/* Native expectations in async callbacks use exactly the scheduler's clock,
 * including the test root's virtual time. The owned timer is awaited by
 * generated code; no polling helper may sleep on the scheduler thread. */
int64_t opal_async_poll_now(void) {
    if (!opal_running_queue || !opal_current_task) abort();
    return opal_queue_now(opal_running_queue);
}

OpalAsyncTask *opal_async_poll_delay(int64_t deadline) {
    int64_t now = opal_async_poll_now();
    int64_t remaining = deadline > now ? deadline - now : 0;
    return opal_async_sleep_ms(remaining < 5 ? (int32_t)remaining : 5);
}

/* A stable min-heap avoids rescanning all parked tasks on every turn. Only
 * the local queue touches these links; remove before making a timer ready. */
static int opal_timer_before(OpalAsyncTask *left, OpalAsyncTask *right) {
    OpalAsyncTimer *a = opal_async_frame(left), *b = opal_async_frame(right);
    if (a->deadline != b->deadline) return a->deadline < b->deadline;
    return a->order < b->order;
}

static void opal_timer_cancel(OpalAsyncQueue *, OpalAsyncTask *);

static void opal_timer_place(OpalAsyncQueue *q, size_t i, OpalAsyncTask *task) {
    OpalAsyncTimer *timer = opal_async_frame(task);
    timer->heap_index = i;
    q->timers[i] = task;
}

static void opal_timer_promote(OpalAsyncQueue *q, size_t i, OpalAsyncTask *task) {
    while (i && opal_timer_before(task, q->timers[(i - 1) / 2])) {
        opal_timer_place(q, i, q->timers[(i - 1) / 2]);
        i = (i - 1) / 2;
    }
    opal_timer_place(q, i, task);
}

static void opal_timer_park(OpalAsyncQueue *q, OpalAsyncTask *task) {
    OpalAsyncTimer *timer = opal_async_frame(task);
    int64_t now = opal_queue_now(q);
    if (timer->armed || timer->duration < 0) abort();
    timer->armed = 1;
    timer->deadline = now > INT64_MAX - timer->duration ? INT64_MAX : now + timer->duration;
    timer->order = q->next_order++;
    opal_async_arm(q, task);
    task->cancel_wait = timer->drain_on_stop ? NULL : opal_timer_cancel;
    if (q->timer_count == q->timer_capacity) {
        if (q->timer_capacity > SIZE_MAX / sizeof(*q->timers) / 2) abort();
        q->timer_capacity = q->timer_capacity ? q->timer_capacity * 2 : 16;
        q->timers = realloc(q->timers, q->timer_capacity * sizeof(*q->timers));
        if (!q->timers) abort();
    }
    opal_timer_promote(q, q->timer_count++, task);
}

/* Arbitrary cancellation must not scan the heap or leave tombstones for
 * long deadlines. Repair the replacement path in either direction. */
static void opal_timer_remove(OpalAsyncQueue *q, OpalAsyncTask *task) {
    OpalAsyncTimer *timer = opal_async_frame(task);
    size_t i = timer->heap_index;
    if (i >= q->timer_count || q->timers[i] != task) abort();
    timer->heap_index = SIZE_MAX;
    OpalAsyncTask *last = q->timers[--q->timer_count];
    q->timers[q->timer_count] = NULL;
    if (i == q->timer_count) return;
    if (i && opal_timer_before(last, q->timers[(i - 1) / 2])) {
        opal_timer_promote(q, i, last);
        return;
    }
    while (2 * i + 1 < q->timer_count) {
        size_t child = 2 * i + 1;
        if (child + 1 < q->timer_count && opal_timer_before(q->timers[child + 1], q->timers[child])) ++child;
        if (!opal_timer_before(q->timers[child], last)) break;
        opal_timer_place(q, i, q->timers[child]);
        i = child;
    }
    opal_timer_place(q, i, last);
}

static void opal_timer_cancel(OpalAsyncQueue *q, OpalAsyncTask *task) {
    OpalAsyncTicket token = task->registration;
    if (!opal_async_decide(q, token, OPAL_EVENT_CANCELLED)) return;
    opal_timer_remove(q, task);
    if (opal_async_drain_ticket(q, token) != task) abort();
    task->cancelled = 1;
    opal_async_complete(q, task);
}

static void opal_timer_wake(OpalAsyncQueue *q) {
    OpalAsyncTask *first = q->timers[0];
    opal_timer_remove(q, first);
    OpalAsyncTicket token = first->registration;
    if (!opal_async_decide(q, token, OPAL_EVENT_COMPLETED)) abort();
    if (opal_async_drain_ticket(q, token) != first) abort();
    OpalAsyncTimer *timer = opal_async_frame(first);
    if (timer->deadline_owner) {
        first->state = OPAL_COMPLETE;
        if (timer->deadline_owner->resume == opal_group_step) opal_group_alarm(timer->deadline_owner);
        else opal_deadline_fire(timer->deadline_owner);
    } else opal_async_schedule(q, first);
}

#include "opal_async_deadline.h"
/* A successful choice has no error packet to receive its loser failures.
 * Transfer the bounded identities to the queue, never to a later caller
 * error. Avoid writing to potentially blocking stderr while tasks run. */
static void opal_choice_diagnostics(OpalAsyncTask *task) {
    OpalAsyncSuppressed *notes = task->suppressed;
    if (!notes) return;
    OpalAsyncSuppressed *out = opal_running_queue->choice_diagnostics;
    if (!out) {
        opal_running_queue->choice_diagnostics = notes;
        task->suppressed = NULL;
        return;
    }
    size_t room = sizeof(out->names) / sizeof(out->names[0]) - out->count;
    size_t moved = notes->count < room ? notes->count : room;
    memcpy(out->names + out->count, notes->names, moved * sizeof(out->names[0]));
    out->count += moved;
    opal_notes_add_omitted(out, notes->omitted);
    opal_notes_add_omitted(out, notes->count - moved);
    opal_notes_retire(notes, moved);
    task->suppressed = NULL;
}

#include "opal_async_batch.h"
#include "opal_async_map.h"
#include "opal_async_channel.h"
#include "opal_async_channel_wait.h"
#include "opal_async_readiness.h"

static void opal_timer_poll(OpalAsyncQueue *q) {
    if (!q->timer_count) return;
    int64_t now = opal_queue_now(q);
    unsigned limit = q->timer_batch ? q->timer_batch : OPAL_TIMER_BATCH;
    for (unsigned i = 0; q->timer_count && i < limit; ++i) {
        OpalAsyncTimer *timer = opal_async_frame(q->timers[0]);
        if (timer->deadline > now) {
            if (q->head) break;
            if (q->virtual_time) q->virtual_ms = timer->deadline;
            else if (opal_io_pending(q) || opal_async_process_stop_fd(q) >= 0) {
                if (opal_io_poll(q, timer->deadline - now)) break;
            } else if (opal_output_pending(q)) opal_output_poll(q, timer->deadline - now);
            else if (opal_sleep_ms((int32_t)(timer->deadline - now)) != 0) abort();
            now = opal_queue_now(q);
            if (now < timer->deadline) break;
        }
        opal_timer_wake(q);
    }
}

/* A seed can shorten a poll interval, never extend the fairness bound or
 * reorder existing FIFO work. This uses no application RNG state. */
static unsigned opal_next_budget(OpalAsyncQueue *q) {
    unsigned limit = q->ready_budget ? q->ready_budget : OPAL_READY_BUDGET;
    if (!q->replay_seed) return limit;
    uint64_t x = q->replay_seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    q->replay_seed = x;
    return 1 + (unsigned)(x % limit);
}

/* Virtual time controls deadlines, not how long an actual turn occupies
 * the owner. Instrumentation must not affect the replay clock. */
static int64_t opal_turn_now(void) {
    int64_t now;
    if (opal_monotonic_time_ms(&now)) abort();
    return now;
}

static OPAL_THREAD_LOCAL OpalTurnObserver opal_turn_observer;
static OPAL_THREAD_LOCAL void *opal_turn_context;

void opal_async_set_turn_observer(OpalTurnObserver observer, void *context) {
    opal_turn_observer = observer;
    opal_turn_context = context;
}

static void opal_record_turn(OpalAsyncQueue *q, int64_t start) {
    int64_t elapsed = opal_turn_now() - start;
    if (elapsed > 0) q->busy_ms += (uint64_t)elapsed;
    if (!q->slow_ms) return;
    if (elapsed > q->longest_ms) q->longest_ms = elapsed;
    if (elapsed < q->slow_ms) return;
    ++q->slow_turns;
    if (opal_turn_observer) return;
#ifdef OPAL_ASYNC_OUTPUT
    char message[192];
    snprintf(message, sizeof(message), OPAL_SLOW_TURN_MESSAGE, elapsed);
    opal_async_diagnostic_string(message);
#endif
}

/* Admission does not transfer captures to lexical owners. Only first
 * dispatch does. Later turns must resume even under stop so generated
 * unwind drains all live owners, including provisional operands. */
static int32_t opal_async_dispatch(OpalAsyncTask *task) {
    if (!task->activated) {
        if (task->stop_requested) {
            opal_async_drop_prefix(task);
            return OPAL_ASYNC_CANCELLED;
        }
        task->activated = 1;
        task->drop_captures = NULL;
    }
    return task->resume(task->frame);
}

static void opal_async_report_notes(const char *, const OpalAsyncSuppressed *);

static OPAL_THREAD_LOCAL OpalAsyncWatchdog *opal_watchdog;
static void opal_watchdog_publish(const OpalAsyncQueue *, OpalAsyncTask *);
static void opal_snapshot_stall(const OpalAsyncQueue *);

static void opal_async_drain(OpalAsyncQueue *queue) {
    OpalAsyncQueue *previous = opal_running_queue;
    opal_running_queue = queue;
#ifdef OPAL_ASYNC_OUTPUT
    opal_terminal_output_barrier = opal_output_barrier;
#endif
    unsigned remaining = opal_next_budget(queue);
    while (queue->head || queue->missing_head || queue->timer_count ||
           opal_output_pending(queue) || opal_io_pending(queue)) {
        /* Admit one committed missing reply per turn, before any blocking
         * poll. An older runnable peer always retains its place in the FIFO. */
        if (queue->missing_head) opal_channel_resume_missing(queue);
        if (!remaining || !queue->head) {
            opal_output_poll(queue, queue->head || queue->timer_count || opal_io_pending(queue) ||
                opal_async_process_stop_fd(queue) >= 0 ? 0 : -1);
            (void)opal_io_poll(queue, queue->head || queue->timer_count ? 0 : -1);
            opal_timer_poll(queue);
            remaining = opal_next_budget(queue);
            if (!queue->head) continue;
        }
        --remaining;
        OpalAsyncTask *task = opal_async_take_ready(queue);
        OpalAsyncTask *saved = opal_current_task;
        opal_current_task = task;
        int64_t start = opal_turn_now();
        /* A resumed continuation has consumed its previous observation. An
         * implicit scope join must not inherit that completed await's site. */
        task->wait_site = NULL;
        task->last_turn = ++queue->turns;
        if (queue->service_alarms) opal_group_track(queue, task, queue->next_order);
        if (opal_watchdog) opal_watchdog_publish(queue, task);
        int32_t action = opal_async_dispatch(task);
        queue->service_owner = NULL;
        if (task->shield_depth && action != OPAL_ASYNC_WAIT &&
            action != OPAL_ASYNC_DONE && action != OPAL_ASYNC_CANCELLED) abort();
        opal_record_turn(queue, start);
        opal_current_task = saved;
        switch (action) {
            case OPAL_ASYNC_YIELD: opal_async_schedule(queue, task); break;
            case OPAL_ASYNC_WAIT:
                opal_scope_park(queue, task);
                break;
            case OPAL_ASYNC_IO_WAIT:
                if (task->state != OPAL_WAITING || !task->registration.generation) abort();
                break;
            case OPAL_ASYNC_CHANNEL_WAIT:
                opal_channel_park(queue, task);
                break;
            case OPAL_ASYNC_GROUP_WAIT:
                opal_group_park(queue, task);
                break;
            case OPAL_ASYNC_MAP_WAIT:
                if ((task->resume != opal_map_step && task->resume != opal_each_step) ||
                    !task->first_child || task->child) abort();
                task->state = OPAL_WAITING;
                break;
            case OPAL_ASYNC_OUTPUT_WAIT:
                opal_output_park(queue, task);
                break;
            case OPAL_ASYNC_TIMER:
                opal_timer_park(queue, task);
                break;
            case OPAL_ASYNC_CANCELLED:
                if (task->result || task->test_failure) {
                    opal_async_check_drained(task);
                    abort();
                }
                task->cancelled = 1;
                opal_async_complete(queue, task);
                break;
            case OPAL_ASYNC_DONE:
                opal_async_complete(queue, task);
                break;
            default: abort();
        }
        /* Publish parked waits before an idle poll can block indefinitely.
         * The dispatched child itself might already have been disposed. */
        if (opal_watchdog && !queue->head && queue->diagnostic_root)
            opal_watchdog_publish(queue, queue->diagnostic_root);
    }
    /* All poll sources are exhausted. Report the still-live task tree before
     * the fatal registration check, while every owner and site is valid. */
    if (queue->registrations.live && queue->diagnostic_root && !opal_leak_observer)
        opal_snapshot_stall(queue);
    free(queue->io);
    queue->io = NULL;
    opal_output_finish(queue);
    if (queue->http) queue->finish_http(queue->http);
    opal_running_queue = previous;
#ifdef OPAL_ASYNC_OUTPUT
    if (!previous) opal_terminal_output_barrier = NULL;
#endif
    if (queue->registrations.live) {
        for (size_t i = 0; i < queue->registrations.capacity; ++i) {
            const OpalAsyncTask *owner = queue->registrations.slots[i].owner;
            if (owner) opal_registration_leak(owner);
        }
        abort();
    }
    free(queue->registrations.slots);
    OpalAsyncRegistry empty = {0};
    queue->registrations = empty;
    free(queue->timers);
    queue->timers = NULL;
    queue->timer_capacity = 0;
    OpalAsyncSuppressed *notes = queue->choice_diagnostics;
    if (notes) {
        opal_async_report_notes("Opalescent: async choice diagnostics\n", notes);
        opal_notes_retire(notes, 0);
        queue->choice_diagnostics = NULL;
    }
}

#ifdef OPAL_VIRTUAL_TEST_REPLAY
/* Ignore malformed or out-of-bounds ambient settings. In particular a
 * negative or overflowing value must not disable the fairness bound. */
static uint64_t opal_async_setting(const char *name, uint64_t fallback, uint64_t maximum) {
    const char *text = getenv(name);
    if (!text || !*text) return fallback;
    uint64_t value = 0;
    for (; *text; ++text) {
        if (*text < '0' || *text > '9') return fallback;
        unsigned digit = (unsigned)(*text - '0');
        if (value > (maximum - digit) / 10) return fallback;
        value = value * 10 + digit;
    }
    return value;
}
#endif

/* Only a root without an enclosing error needs the diagnostic fallback.
 * Emit after draining: stderr may block, and must never stall a sibling. */
static void opal_async_report_notes(const char *heading, const OpalAsyncSuppressed *notes) {
    fputs(heading, stderr);
    if (!notes) return;
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    for (size_t i = 0; i < notes->count; ++i) {
        /* Each staged child owns a separate bounded error graph. */
        size_t remaining = OPAL_ERROR_MAX_BYTES;
        opal_report_suppressed(notes->names[i], 1, &remaining);
    }
#else
    for (size_t i = 0; i < notes->count; ++i)
        fprintf(stderr, "  Suppressed: %s\n", notes->names[i]);
#endif
    if (notes->omitted) fprintf(stderr, "  %zu more suppressed\n", notes->omitted);
}

#ifdef OPAL_WORK_DOMAINS
static OpalWorkGrace *opal_group_work_grace(OpalAsyncTask *);
#include "opal_worker_call.h"
#endif
#ifdef OPAL_PROCESS_DOMAINS
#include "opal_isolated_task.h"
#endif

/* A fresh queue per root prevents virtual clock state crossing test cases. */
static void opal_async_drive(OpalAsyncTask *root, int virtual_time) {
    OpalAsyncQueue queue = {0};
    queue.diagnostic_root = root;
    queue.virtual_time = virtual_time;
    queue.ready_budget = OPAL_READY_BUDGET;
    queue.timer_batch = OPAL_TIMER_BATCH;
#ifdef OPAL_ASYNC_DEBUG
    queue.slow_ms = 100;
#endif
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    if (virtual_time) {
        queue.ready_budget = (unsigned)opal_async_setting("OPAL_ASYNC_READY_BUDGET", OPAL_READY_BUDGET, 4096);
        queue.timer_batch = (unsigned)opal_async_setting("OPAL_ASYNC_TIMER_BATCH", OPAL_TIMER_BATCH, 4096);
        queue.replay_seed = opal_async_setting("OPAL_ASYNC_SEED", 0, UINT64_MAX);
        queue.slow_ms = (int64_t)opal_async_setting("OPAL_ASYNC_LONG_TURN_MS", (uint64_t)queue.slow_ms, INT32_MAX);
    }
#endif
#ifdef OPAL_PROCESS_DOMAINS
    OpalIsolatedTaskScope process_scope;
    opal_isolated_task_enter(&process_scope);
#endif
    opal_async_schedule(&queue, root);
    opal_async_drain(&queue);
#ifdef OPAL_PROCESS_DOMAINS
    opal_isolated_task_leave(&process_scope);
#endif
#ifdef OPAL_WORK_DOMAINS
    if (opal_work_reserved[0] || opal_work_reserved[1] || opal_work_bytes[0] || opal_work_bytes[1]) abort();
    opal_pool_close(&opal_cpu_pool);
    opal_pool_close(&opal_blocking_pool);
#endif
    opal_shutdown_release(&queue);
    if (root->state != OPAL_COMPLETE) abort();
#ifdef OPAL_PROCESS_DOMAINS
    /* The process dispatcher owns a sentinel outside this queue. A cancelled
     * async entry has no packet, even when its ordinary success type is void. */
    if (opal_process_active_child && root->cancelled && opal_current_task)
        opal_current_task->stop_requested = 1;
#endif
    if (root->suppressed && !root->cancelled)
        opal_async_report_notes("Opalescent: async cancellation report\n", root->suppressed);
    if (queue.slow_turns && opal_turn_observer)
        opal_turn_observer(queue.slow_turns, queue.longest_ms, opal_turn_context);
}

void opal_async_run(OpalAsyncTask *root) { opal_async_drive(root, 0); }
void opal_async_run_virtual(OpalAsyncTask *root) { opal_async_drive(root, 1); }

/* Generated terminal paths have already drained managed slots. The caller
 * consumes the outcome before reclaiming this raw allocation. */
/* Forwarded notes and recursively disposed packets belong to the outermost
 * observed child, not to whichever inner task finished first. */
static uint64_t opal_reporting_admission(uint64_t admission) {
    uint64_t enclosing = opal_current_task->reporting;
    if (!enclosing) opal_current_task->reporting = admission;
    return enclosing;
}

uint64_t opal_reporting_enter(const OpalAsyncTask *child) {
    return opal_reporting_admission(child->admission);
}

void opal_reporting_leave(uint64_t enclosing) {
    opal_current_task->reporting = enclosing;
}

void opal_async_release(OpalAsyncTask *task) {
    if (task->state != OPAL_COMPLETE || task->result || task->waiter) abort();
    /* A cooperative stop has no application packet. Forward its unread
     * failures at observation, not at completion in scheduler order. */
    if (opal_current_task && task->suppressed) {
        uint64_t enclosing = opal_reporting_enter(task);
        OpalAsyncSuppressed *notes = task->suppressed;
        for (size_t i = 0; i < notes->count; ++i) opal_async_suppress(notes->names[i]);
        opal_reporting_leave(enclosing);
        if (notes->omitted) opal_notes_add_omitted(opal_async_notes_for(opal_current_task), notes->omitted);
    }
    if (task->resume == opal_group_step) opal_group_retire(opal_async_frame(task));
    opal_async_free_frame(task);
}

/* Explicit cancellation consumes a started observation right. A committed
 * independent failure is transferred, not reported as a cooperative stop.
 * The caller still releases the detached frame after parent arbitration. */
char *opal_async_cancel_result(OpalAsyncTask *child, int64_t error_offset) {
    if (!opal_current_task || child->state != OPAL_COMPLETE || child->owner || child->waiter ||
        !child->dispose_result || child->test_failure) abort();
    if (!child->result) return NULL;
    if (error_offset >= 0) {
        char *error = NULL;
        memcpy(&error, (const unsigned char *)child->result + error_offset, sizeof(error));
        if (error) {
            /* This is a checked observation, not a synthetic cancellation.
             * Adopt provider pins and snapshot the same origin as await. */
            void *taken = opal_std_async_take_checked(child, (uint64_t)error_offset);
            memcpy(&error, (const unsigned char *)taken + error_offset, sizeof(error));
            return error;
        }
    }
    void *packet = child->result;
    child->result = NULL;
    uint64_t enclosing = opal_reporting_enter(child);
    char *failure = NULL;
    if (opal_current_task->unread_failure) abort();
    opal_current_task->unread_failure = &failure;
    child->dispose_result(packet);
    opal_current_task->unread_failure = NULL;
    opal_reporting_leave(enclosing);
    return failure;
}

/* A joined child may have raced with cancellation and published a real
 * outcome. Invoke its typed visitor while all provider pins are still live.
 * A cooperative stop and an assertion abort have no application packet. */
void opal_async_dispose(OpalAsyncTask *task) {
    if (!opal_current_task || task->state != OPAL_COMPLETE || task->owner || task->waiter) abort();
    uint64_t enclosing = opal_reporting_enter(task);
    if (task->test_failure && !opal_current_task->test_failure)
        opal_current_task->test_failure = task->test_failure;
    if (task->result) {
        if (!task->dispose_result || task->cancelled || task->test_failure) abort();
        void *packet = task->result;
        task->result = NULL;
        task->dispose_result(packet);
    }
    opal_async_release(task);
    opal_reporting_leave(enclosing);
}

#include "opal_async_each.h"
#include "opal_async_group.h"
#include "opal_async_snapshot.h"

/* An interrupted entry has no language result, not even a void success.
 * Its scheduler has already drained all registrations and lexical owners. */
void opal_async_cancel_entry(OpalAsyncTask *task) {
    if (!opal_async_child_cancelled(task)) abort();
    opal_async_report_notes("Opalescent: async entry cancelled\n", task->suppressed);
    opal_async_release(task);
    exit(EXIT_FAILURE);
}

/* Only generated native terminal paths consume this channel. The first
 * joined assertion wins after all children and lexical actions have drained.
 * A competing supervised error must not remain in the discarded frame. */
uint64_t opal_async_take_joined_failure(int32_t already_aborted) {
    OpalAsyncTask *owner = opal_current_task;
    if (!owner || owner->first_child || owner->child) abort();
    uint64_t failure = owner->test_failure;
    owner->test_failure = 0;
    if ((already_aborted || failure) && owner->supervised_error) {
        opal_async_suppress(owner->supervised_error);
#ifdef OPAL_ERROR_MAX_SUPPRESSED
        opal_string_release(owner->supervised_error);
#endif
        owner->supervised_error = NULL;
    }
    return failure;
}

uint64_t opal_async_test_failure(OpalAsyncTask *task) {
    if (task->state != OPAL_COMPLETE) abort();
    uint64_t failure = task->test_failure;
    if (failure) opal_async_release(task);
    return failure;
}
