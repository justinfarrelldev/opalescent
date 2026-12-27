/**
 * opal_rc.c — Perceus Reference Counting Runtime for Opalescent
 *
 * See opal_rc.h for the full memory layout and API documentation.
 *
 * Implementation notes:
 * - Private tracking storage precedes the ABI header and payload.
 *   The user-visible pointer is (header + 1), i.e., the payload starts
 *   immediately after the header.
 * - opal_rc_drop_iterative uses a dynamically-growing stack (initial capacity
 *   OPAL_DROP_STACK_INIT) to process children without recursion.
 * - Weak references hold a pointer to the OpalRcHeader. The header is freed
 *   only when both refcount == 0 AND weak_count == 0.
 */

#include "opal_portability.h"
#define OPAL_RC_DEBUG_NOTES_IMPLEMENTED 1
#include "opal_rc.h"
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "opal_module_pin.h"

typedef void (*OpalDropCallback)(void *, void ***, size_t *, size_t *);

/* Initial capacity of the iterative drop work-list stack. */
#define OPAL_DROP_STACK_INIT 64

enum OpalTraversal { OPAL_OPAQUE, OPAL_LEAF, OPAL_VISITOR };

typedef struct OpalRcTrackedAllocation {
    /* Private to this runtime, never serialized or read by generated code.
     * Check the size before narrowing; never truncate a request into a match. */
    uint64_t tracked_bytes : 56;
    uint64_t counter_kind : 5;
    uint64_t destroying : 1;
    uint64_t traversal : 2;
    void *callback_module;
    OpalRcHeader header;
} OpalRcTrackedAllocation;

OPAL_STATIC_ASSERT(OPAL_RC_DEBUG_COUNTER_KIND_COUNT <= 32, "counter kind exceeds five bits");
OPAL_STATIC_ASSERT(sizeof(OpalRcTrackedAllocation) == 40,
                   "RC prefix must fit in two private words plus ABI header");

typedef struct OpalRcDebugCounterEntry {
    size_t alloc_count;
    size_t free_count;
    size_t live_count;
} OpalRcDebugCounterEntry;

/* Each execution domain stays on its owning thread. Neither these totals
 * nor the RC headers they account for travel with a submitted job. */
static OPAL_THREAD_LOCAL size_t opal_runtime_live_bytes;
static OPAL_THREAD_LOCAL size_t opal_runtime_peak_bytes;
static OPAL_THREAD_LOCAL OpalRcDebugCounterEntry opal_rc_debug_counters[OPAL_RC_DEBUG_COUNTER_KIND_COUNT];

#if defined(OPAL_ENABLE_INTERNAL_TESTING)
static OPAL_THREAD_LOCAL int opal_test_fail_next_allocation;
static OPAL_THREAD_LOCAL size_t opal_test_reuse_count;

static int opal_test_should_fail_allocation(void) {
    if (!opal_test_fail_next_allocation) {
        return 0;
    }
    opal_test_fail_next_allocation = 0;
    return 1;
}

void opal_test_fail_next_allocation_for_test(void) {
    opal_test_fail_next_allocation = 1;
}

void opal_test_reset_allocation_failure_for_test(void) {
    opal_test_fail_next_allocation = 0;
}

void *opal_test_malloc_for_test(size_t size) {
    return opal_test_should_fail_allocation() ? NULL : malloc(size);
}

void *opal_test_calloc_for_test(size_t count, size_t size) {
    return opal_test_should_fail_allocation() ? NULL : calloc(count, size);
}

void *opal_test_realloc_for_test(void *ptr, size_t size) {
    return opal_test_should_fail_allocation() ? NULL : realloc(ptr, size);
}
#endif

#if defined(OPAL_ENABLE_INTERNAL_TESTING)
#define malloc(size) opal_test_malloc_for_test(size)
#define calloc(count, size) opal_test_calloc_for_test(count, size)
#define realloc(ptr, size) opal_test_realloc_for_test(ptr, size)
#endif

/* -------------------------------------------------------------------------
 * Internal helpers
 * ---------------------------------------------------------------------- */

/**
 * obj_to_header — get the OpalRcHeader* from a payload pointer.
 * The header immediately precedes the payload in memory.
 */
static OpalRcHeader *obj_to_header(void *obj) {
    return ((OpalRcHeader *)obj) - 1;
}

static const OpalRcHeader *obj_to_header_const(const void *obj) {
    return ((const OpalRcHeader *)obj) - 1;
}

static OpalRcTrackedAllocation *header_to_allocation(OpalRcHeader *header) {
    return (OpalRcTrackedAllocation *)((unsigned char *)header - offsetof(OpalRcTrackedAllocation, header));
}

static const OpalRcTrackedAllocation *header_to_allocation_const(const OpalRcHeader *header) {
    return (const OpalRcTrackedAllocation *)((const unsigned char *)header - offsetof(OpalRcTrackedAllocation, header));
}

static size_t header_tracked_bytes(const OpalRcHeader *header) {
    return header_to_allocation_const(header)->tracked_bytes;
}

static OpalRcDebugCounterKind header_counter_kind(const OpalRcHeader *header) {
    return header_to_allocation_const(header)->counter_kind;
}

static int opal_rc_debug_counter_kind_valid(OpalRcDebugCounterKind kind) {
    return kind > OPAL_RC_DEBUG_COUNTER_NONE && kind < OPAL_RC_DEBUG_COUNTER_KIND_COUNT;
}

static void opal_runtime_account_alloc(size_t tracked_bytes) {
    if (tracked_bytes > SIZE_MAX - opal_runtime_live_bytes) abort();
    opal_runtime_live_bytes += tracked_bytes;
    if (opal_runtime_live_bytes > opal_runtime_peak_bytes) {
        opal_runtime_peak_bytes = opal_runtime_live_bytes;
    }
}

static void opal_runtime_account_free(size_t tracked_bytes) {
    if (tracked_bytes > opal_runtime_live_bytes) abort();
    opal_runtime_live_bytes -= tracked_bytes;
}

static size_t opal_array_normalize_align(size_t elem_align) {
    return elem_align == 0 ? (size_t)1 : elem_align;
}

static uintptr_t opal_array_align_address_up(uintptr_t value, size_t alignment) {
    size_t align = opal_array_normalize_align(alignment);
    uintptr_t remainder = value % (uintptr_t)align;
    if (remainder == 0) {
        return value;
    }
    return value + ((uintptr_t)align - remainder);
}

static int opal_size_add_overflow(size_t left, size_t right, size_t *out) {
    if (left > (SIZE_MAX - right)) {
        return 1;
    }
    *out = left + right;
    return 0;
}

static int opal_size_mul_overflow(size_t left, size_t right, size_t *out) {
    if (left != 0 && right > (SIZE_MAX / left)) {
        return 1;
    }
    *out = left * right;
    return 0;
}

/* Retain the provider through both live objects and queued drop work. */
static void *opal_rc_pin_callback(OpalDropCallback callback) {
    return opal_pin_address((uintptr_t)callback);
}

static void opal_rc_fatal_drop_stack_oom(void) {
    fputs("Runtime error: out of memory while growing iterative RC drop stack\n", stderr);
    fflush(stderr);
    _Exit(EXIT_FAILURE);
}

static void opal_rc_grow_drop_stack(void ***stack, size_t *stack_cap) {
    size_t new_cap = 0;
    void **new_stack = NULL;

    if (*stack_cap > SIZE_MAX / sizeof(void *) / 2) {
        opal_rc_fatal_drop_stack_oom();
    }
    new_cap = *stack_cap * 2;

    /* The first segment belongs to the caller's stack frame. Only spill
     * segments are heap allocations. Callbacks enqueue via opal_rc_drop_child. */
    if (*stack_cap == OPAL_DROP_STACK_INIT) {
        new_stack = (void **)malloc(new_cap * sizeof(void *));
        if (new_stack) memcpy(new_stack, *stack, *stack_cap * sizeof(void *));
    } else {
        new_stack = (void **)realloc(*stack, new_cap * sizeof(void *));
    }
    if (!new_stack) {
        opal_rc_fatal_drop_stack_oom();
    }

    *stack = new_stack;
    *stack_cap = new_cap;
}

static OpalArrayPayloadHeader *opal_array_header(void *array) {
    return (OpalArrayPayloadHeader *)array;
}

static const OpalArrayPayloadHeader *opal_array_header_const(const void *array) {
    return (const OpalArrayPayloadHeader *)array;
}

/* -------------------------------------------------------------------------
 * Public API
 * ---------------------------------------------------------------------- */

/* Generated infallible allocation sites share this guard. Fallible runtime
 * routines keep the nullable allocator ABI for recovery and retry. */
void opal_require_allocation(const void *value) {
    if (!value) {
        fputs("Runtime error: out of memory creating managed value\n", stderr);
        exit(EXIT_FAILURE);
    }
}

void *opal_rc_alloc(size_t payload_size,
                    void (*drop_children_fn)(void *, void ***, size_t *, size_t *)) {
    return opal_rc_alloc_tracked(payload_size, drop_children_fn, OPAL_RC_DEBUG_COUNTER_OTHER_OBJECTS);
}

/* A closure may outlive the provider of a captured synchronous function.
 * Keep this edge separate from the closure's own thunk and drop callback.
 * The ordinary RC worklist releases it after the last closure share. */
static void opal_rc_release_provider(void *payload, void ***stack, size_t *top, size_t *cap) {
    (void)stack;
    (void)top;
    (void)cap;
    opal_unpin_address(*(void **)payload);
}

void *opal_rc_capture_provider(void *code) {
    void *module = opal_pin_address((uintptr_t)code);
    if (!module) return NULL; /* Permanent executable. */
    void **owner = opal_rc_alloc(sizeof(*owner), opal_rc_release_provider);
    if (!owner) abort();
    *owner = module;
    return owner;
}

static void *opal_rc_allocate_payload(size_t payload_size,
                                      void (*drop_children_fn)(void *, void ***, size_t *, size_t *),
                                      OpalRcDebugCounterKind counter_kind, int clear_payload) {
    size_t allocation_size = 0;
    size_t tracked_bytes = 0;
    OpalRcTrackedAllocation *allocation = NULL;
    OpalRcHeader *header = NULL;
    void *payload = NULL;

    if (opal_size_add_overflow(sizeof(OpalRcTrackedAllocation), payload_size, &allocation_size)) {
        return NULL;
    }
    if (opal_size_add_overflow(sizeof(OpalRcHeader), payload_size, &tracked_bytes) ||
        tracked_bytes >= (UINT64_C(1) << 56) ||
        (unsigned)counter_kind >= OPAL_RC_DEBUG_COUNTER_KIND_COUNT) {
        return NULL;
    }

    allocation = (OpalRcTrackedAllocation *)malloc(allocation_size);
    if (!allocation) return NULL;

    allocation->tracked_bytes = tracked_bytes;
    allocation->counter_kind = counter_kind;
    allocation->destroying = 0;
    allocation->traversal = OPAL_OPAQUE;
    allocation->callback_module = opal_rc_pin_callback(drop_children_fn);
    header = &allocation->header;
    header->refcount = 1;
    header->weak_count = 0;
    header->drop_children_fn = drop_children_fn;

    payload = (void *)(header + 1);
    if (clear_payload) memset(payload, 0, payload_size);
    opal_runtime_account_alloc(tracked_bytes);
    opal_rc_debug_note_alloc(counter_kind);

    return payload;
}

void *opal_rc_alloc_tracked(size_t payload_size,
                            void (*drop_children_fn)(void *, void ***, size_t *, size_t *),
                            OpalRcDebugCounterKind counter_kind) {
    return opal_rc_allocate_payload(payload_size, drop_children_fn, counter_kind, 1);
}

void *opal_std_rc_alloc_bytes_buffer(size_t size) {
    return opal_rc_allocate_payload(size, NULL, OPAL_RC_DEBUG_COUNTER_BYTES, 0);
}

void *opal_rc_alloc_string_buffer(size_t size,
                                  void (*unlink_string)(void *, void ***, size_t *, size_t *)) {
    return opal_rc_allocate_payload(size, unlink_string, OPAL_RC_DEBUG_COUNTER_STRINGS, 0);
}

void *opal_adopt_file_metadata(void *raw) {
    if (!raw) return NULL;
    OpalRawFileMetadata *value = opal_rc_alloc_tracked(sizeof(*value), NULL,
        OPAL_RC_DEBUG_COUNTER_METADATA_PERMISSIONS);
    if (!value) {
        fputs("Runtime error: out of memory adopting metadata\n", stderr);
        exit(EXIT_FAILURE);
    }
    memcpy(value, raw, sizeof(*value));
    free(raw);
    opal_rc_debug_note_free(OPAL_RC_DEBUG_COUNTER_METADATA_PERMISSIONS);
    return value;
}

int opal_rc_is_unique(const void *obj) {
    if (!obj) return 0;

    const OpalRcHeader *header = obj_to_header_const(obj);
    return header->refcount == 1 ? 1 : 0;
}

/* Only pay for checking descendants when a dynamic weak observer exists. */
static OPAL_THREAD_LOCAL size_t dynamic_observers;

void opal_rc_mark_visitor(void *obj) {
    if (obj) header_to_allocation(obj_to_header(obj))->traversal = OPAL_VISITOR;
}

void opal_rc_set_leaf(void *obj, int leaf) {
    header_to_allocation(obj_to_header(obj))->traversal = leaf ? OPAL_LEAF : OPAL_OPAQUE;
}

/* A bounded, read-only walk. Never run an opaque finalizer, allocate memory
 * or recurse here. Repeated edges (including cycles) consume the same budget;
 * on overflow decline the optimization, preserving the lexical owner. */
#define OPAL_VISIT_LIMIT 64u
static int opal_rc_unobserved_graph(const void *obj, int protect_future) {
    void *queue[OPAL_VISIT_LIMIT] = { (void *)obj };
    void **entries = queue;
    size_t end = 1, probe = 0;
    for (size_t i = 0; i < end; ++i) {
        const OpalRcHeader *header = obj_to_header_const(queue[i]);
        /* Caller checked the root, including any append snapshot. Never
         * discount a child share, even when it points back to that root. */
        if (header->weak_count || (i && protect_future && header->refcount != 1)) return 0;
        if (!header->drop_children_fn) continue;
        const OpalRcTrackedAllocation *allocation = header_to_allocation_const(header);
        if (allocation->traversal == OPAL_LEAF) continue;
        if (allocation->traversal != OPAL_VISITOR) return 0;
        if (allocation->counter_kind == OPAL_RC_DEBUG_COUNTER_ARRAYS &&
            opal_array_header_const(queue[i])->len > OPAL_VISIT_LIMIT) return 0;
        header->drop_children_fn(queue[i], &entries, &end, &probe);
        if (end > OPAL_VISIT_LIMIT) return 0;
    }
    return 1;
}

static int opal_rc_has_unobserved_owners(const void *obj, size_t owners, int protect_future) {
    if (!obj) return 0;
    const OpalRcHeader *header = obj_to_header_const(obj);
    if (header->refcount != owners || header->weak_count) return 0;
    if (!header->drop_children_fn || (!protect_future && !dynamic_observers)) return 1;
    return opal_rc_unobserved_graph(obj, protect_future);
}

/* A future weak_ref can reach even a currently unobserved descendant
 * through a surviving share. Only retire a lexical owner when every strong
 * edge is private. Overwrite and ordinary destruction have no such barrier. */
int opal_rc_can_end_lifetime(const void *obj) {
    return opal_rc_has_unobserved_owners(obj, 1, 1);
}

int opal_rc_can_end_lifetime_with_snapshot(const void *obj) {
    return opal_rc_has_unobserved_owners(obj, 2, 1);
}

int opal_rc_is_reuse_eligible(const void *obj) {
    return opal_rc_has_unobserved_owners(obj, 1, 0);
}

int opal_rc_is_reuse_eligible_with_snapshot(const void *obj) {
    return opal_rc_has_unobserved_owners(obj, 2, 0);
}

int opal_rc_can_reuse(const void *obj, size_t payload_size) {
    return opal_rc_is_reuse_eligible(obj) &&
        header_tracked_bytes(obj_to_header_const(obj)) - sizeof(OpalRcHeader) == payload_size;
}

void opal_rc_inc(void *obj) {
    if (!obj) return;
    OpalRcHeader *header = obj_to_header(obj);
    if (!header->refcount || header->refcount == SIZE_MAX) abort();
    header->refcount++;
}

void opal_rc_dec(void *obj) {
    if (!obj) return;
    OpalRcHeader *header = obj_to_header(obj);
    if (header->refcount == 0) abort();
    header->refcount--;
    if (header->refcount == 0) {
        opal_rc_drop_iterative(obj);
    }
}

void opal_rc_drop_child(void *obj,
                        void ***stack,
                        size_t *stack_top,
                        size_t *stack_cap) {
    if (!obj) return;

    /* Zero capacity is reserved for the bounded observer probe. */
    if (!*stack_cap) {
        if (*stack_top < OPAL_VISIT_LIMIT) (*stack)[(*stack_top)++] = obj;
        else *stack_top = OPAL_VISIT_LIMIT + 1;
        return;
    }
    if (*stack_top == *stack_cap) {
        opal_rc_grow_drop_stack(stack, stack_cap);
    }

    (*stack)[(*stack_top)++] = obj;
}

void opal_runtime_reset_heap_accounting(void) {
    /* Never erase the obligations of allocations still outstanding. */
    opal_runtime_peak_bytes = opal_runtime_live_bytes;
}

size_t opal_std_rc_payload_size(const void *payload) {
    return payload ? header_tracked_bytes(obj_to_header_const(payload)) - sizeof(OpalRcHeader) : 0;
}

size_t opal_std_rc_allocation_size(const void *payload) {
    if (!payload) return 0;
    /* Allocation checked this sum before accepting the payload. */
    return header_tracked_bytes(obj_to_header_const(payload)) + offsetof(OpalRcTrackedAllocation, header);
}

size_t opal_runtime_live_heap_bytes(void) {
    return opal_runtime_live_bytes;
}

size_t opal_runtime_peak_heap_bytes(void) {
    return opal_runtime_peak_bytes;
}

void opal_rc_debug_note_alloc(OpalRcDebugCounterKind kind) {
    if (!opal_rc_debug_counter_kind_valid(kind)) {
        return;
    }

    opal_rc_debug_counters[kind].alloc_count++;
    opal_rc_debug_counters[kind].live_count++;
}

void opal_rc_debug_note_free(OpalRcDebugCounterKind kind) {
    if (!opal_rc_debug_counter_kind_valid(kind)) {
        return;
    }

    OpalRcDebugCounterEntry *entry = &opal_rc_debug_counters[kind];
    if (!entry->live_count) {
#if defined(OPAL_ENABLE_INTERNAL_TESTING)
        fprintf(stderr, "invalid free history for allocation kind %d\n", (int)kind);
        abort();
#else
        return;
#endif
    }
    entry->free_count++;
    entry->live_count--;
}

static void opal_rc_free_allocation(OpalRcHeader *header) {
    opal_rc_debug_note_free(header_counter_kind(header));
    opal_runtime_account_free(header_tracked_bytes(header));
    free(header_to_allocation(header));
}

static void opal_rc_destroy_payload(void *obj, void ***stack, size_t *top, size_t *cap) {
    OpalRcHeader *header = obj_to_header(obj);
    OpalRcTrackedAllocation *allocation = header_to_allocation(header);
    allocation->destroying = 1;
    if (header->drop_children_fn) {
        header->drop_children_fn(obj, stack, top, cap);
        header->drop_children_fn = NULL;
        opal_unpin_address(allocation->callback_module);
        allocation->callback_module = NULL;
    }
    allocation->destroying = 0;
    if (header->weak_count == 0) {
        opal_rc_free_allocation(header);
    }
}

/* Each queued pointer represents one still-owned edge, including duplicates. */
static void opal_rc_drain_drop_stack(void **stack, size_t stack_top, size_t stack_cap) {
    while (stack_top > 0) {
        void *obj = stack[--stack_top];
        OpalRcHeader *header = obj_to_header(obj);
        if (!header->refcount) abort();
        if (--header->refcount == 0) {
            opal_rc_destroy_payload(obj, &stack, &stack_top, &stack_cap);
        }
    }
    if (stack_cap > OPAL_DROP_STACK_INIT) free(stack);
}

void opal_rc_drop_iterative(void *root_obj) {
    if (!root_obj || obj_to_header(root_obj)->refcount != 0) return;

    if (!obj_to_header(root_obj)->drop_children_fn) {
        if (!obj_to_header(root_obj)->weak_count) opal_rc_free_allocation(obj_to_header(root_obj));
        return;
    }
    size_t stack_cap = OPAL_DROP_STACK_INIT;
    size_t stack_top = 0;
    void *local[OPAL_DROP_STACK_INIT];
    void **stack = local;
    opal_rc_destroy_payload(root_obj, &stack, &stack_top, &stack_cap);
    opal_rc_drain_drop_stack(stack, stack_top, stack_cap);
}

void opal_rc_reuse(void *obj,
                   void (*new_drop_fn)(void *, void ***, size_t *, size_t *),
                   size_t payload_size) {
    if (!opal_rc_can_reuse(obj, payload_size)) return;
#if defined(OPAL_ENABLE_INTERNAL_TESTING)
    opal_test_reuse_count++;
#endif

    OpalRcHeader *header = obj_to_header(obj);
    OpalRcTrackedAllocation *allocation = header_to_allocation(header);
    /* Acquire the new pin before releasing the old one: both callbacks may
     * reside in the same already-retired library. */
    void *new_module = new_drop_fn == header->drop_children_fn
        ? allocation->callback_module : opal_rc_pin_callback(new_drop_fn);
    if (header->drop_children_fn) {
        size_t stack_cap = OPAL_DROP_STACK_INIT;
        size_t stack_top = 0;
        void *local[OPAL_DROP_STACK_INIT];
        void **stack = local;
        header->drop_children_fn(obj, &stack, &stack_top, &stack_cap);
        opal_rc_drain_drop_stack(stack, stack_top, stack_cap);
    }

    if (new_drop_fn != header->drop_children_fn) {
        opal_unpin_address(allocation->callback_module);
        allocation->callback_module = new_module;
    }
    memset(obj, 0, payload_size);
    header->refcount = 1;
    header->weak_count = 0;
    allocation->traversal = OPAL_OPAQUE;
    header->drop_children_fn = new_drop_fn;
}

void *opal_rc_alloc_reusing(void *old, size_t payload_size,
                            void (*drop_fn)(void *, void ***, size_t *, size_t *)) {
    if (opal_rc_can_reuse(old, payload_size)) {
        opal_rc_reuse(old, drop_fn, payload_size);
        return old;
    }
    opal_rc_dec(old);
    return opal_rc_alloc(payload_size, drop_fn);
}

size_t opal_array_data_offset(const void *array, size_t elem_align) {
    uintptr_t payload_addr = (uintptr_t)array;
    uintptr_t payload_end = payload_addr + (uintptr_t)sizeof(OpalArrayPayloadHeader);
    uintptr_t aligned_data = opal_array_align_address_up(payload_end, elem_align);
    return (size_t)(aligned_data - payload_addr);
}

static void *opal_array_allocate(void *old_array, size_t elem_size, size_t elem_align,
                                 size_t len, size_t cap, int clear_payload,
                                 void (*drop_children_fn)(void *, void ***, size_t *, size_t *)) {
    size_t normalized_align = opal_array_normalize_align(elem_align);
    size_t max_padding = normalized_align - (size_t)1;
    size_t header_bytes = 0;
    size_t capacity = cap < len ? len : cap;
    size_t element_bytes = 0;
    size_t payload_size = 0;
    void *array = NULL;
    OpalArrayPayloadHeader *header = NULL;

    if (opal_size_add_overflow(sizeof(OpalArrayPayloadHeader), max_padding, &header_bytes) ||
        opal_size_mul_overflow(elem_size, capacity, &element_bytes) ||
        opal_size_add_overflow(header_bytes, element_bytes, &payload_size)) {
        opal_rc_dec(old_array);
        return NULL;
    }

    if (opal_rc_can_reuse(old_array, payload_size)) {
        opal_rc_reuse(old_array, drop_children_fn, payload_size);
        array = old_array;
    } else {
        opal_rc_dec(old_array);
        array = opal_rc_allocate_payload(payload_size, drop_children_fn,
                                         OPAL_RC_DEBUG_COUNTER_ARRAYS, clear_payload);
    }
    if (!array) {
        return NULL;
    }

    header = opal_array_header(array);
    header->len = len;
    header->cap = capacity;

    return array;
}

void *opal_std_array_reserve_private(size_t elem_size, size_t elem_align, size_t len, size_t cap,
                                     void (*drop_children_fn)(void *, void ***, size_t *, size_t *)) {
    if (len) return NULL;
    return opal_array_allocate(NULL, elem_size, elem_align, 0, cap, 0, drop_children_fn);
}

void *opal_array_alloc_reusing(void *old_array, size_t elem_size, size_t elem_align,
                               size_t len, size_t cap,
                               void (*drop_children_fn)(void *, void ***, size_t *, size_t *)) {
    return opal_array_allocate(old_array, elem_size, elem_align, len, cap, 1, drop_children_fn);
}

void *opal_array_alloc(size_t elem_size,
                       size_t elem_align,
                       size_t len,
                       size_t cap,
                       void (*drop_children_fn)(void *, void ***, size_t *, size_t *)) {
    return opal_array_alloc_reusing(NULL, elem_size, elem_align, len, cap, drop_children_fn);
}

size_t opal_array_len(const void *array) {
    if (!array) return 0;
    return opal_array_header_const(array)->len;
}

size_t opal_array_cap(const void *array) {
    if (!array) return 0;
    return array ? opal_array_header_const(array)->cap : 0;
}

void opal_array_set_len(void *array, size_t len) {
    if (!array) return;
    opal_array_header(array)->len = len;
}

void opal_array_set_cap(void *array, size_t cap) {
    if (!array) return;
    opal_array_header(array)->cap = cap;
}

void *opal_array_data(void *array, size_t elem_align) {
    if (!array) return NULL;
    return (void *)((unsigned char *)array + opal_array_data_offset(array, elem_align));
}

const void *opal_array_data_const(const void *array, size_t elem_align) {
    if (!array) return NULL;
    return (const void *)((const unsigned char *)array + opal_array_data_offset(array, elem_align));
}

/* Track shares, not addresses of globals in potentially retired modules. */
typedef struct OpalModuleRoot {
    void *value;
    struct OpalModuleRoot *previous;
} OpalModuleRoot;
static OPAL_THREAD_LOCAL OpalModuleRoot *module_roots;

/* The checked project loader serializes invocations. Retain no addresses
 * of module globals here: accessors compare their own local stamp instead. */
uint64_t opal_std_root_generation = 1;

void opal_rc_register_module_root(void *obj) {
    if (!obj) return;
    OpalModuleRoot *root = malloc(sizeof(*root));
    if (!root) {
        fputs("Runtime error: out of memory recording module owner\n", stderr);
        exit(EXIT_FAILURE);
    }
    root->value = obj;
    root->previous = module_roots;
    module_roots = root;
}

/* Worker teardown cannot advance the host's generation: a checked image
 * may still have live caches on its invoking thread. */
void opal_rc_release_domain_roots(void) {
    while (module_roots) {
        OpalModuleRoot *root = module_roots;
        module_roots = root->previous;
        opal_rc_dec(root->value);
        free(root);
    }
}

void opal_rc_release_module_roots(void) {
    if (++opal_std_root_generation == 0) abort();
    opal_rc_release_domain_roots();
}

static void opal_weak_drop_payload(void *payload, void ***stack, size_t *top, size_t *cap) {
    (void)stack;
    (void)top;
    (void)cap;
    OpalWeakRef *weak = payload;
    OpalRcHeader *header = weak->header;
    if (!header || !header->weak_count || !dynamic_observers) abort();
    dynamic_observers--;
    if (--header->weak_count == 0 && header->refcount == 0 &&
        !header_to_allocation(header)->destroying) {
        opal_rc_free_allocation(header);
    }
}

OpalWeakRef *opal_weak_alloc(void *strong_obj) {
    if (!strong_obj) return NULL;

    OpalWeakRef *weak = opal_rc_alloc_tracked(sizeof(*weak), opal_weak_drop_payload, OPAL_RC_DEBUG_COUNTER_WEAK_HANDLES);
    if (!weak) return NULL;

    OpalRcHeader *header = obj_to_header(strong_obj);
    if (!header->refcount || dynamic_observers == SIZE_MAX) abort();
    dynamic_observers++;
    header->weak_count++;
    weak->header = header;

    return weak;
}

/* Keep loader bookkeeping private: the public weak payload and the RC
 * header are also used by separately compiled synchronous modules. */
typedef struct {
    OpalWeakRef weak;
    void *provider;
} OpalStaticWeak;

static void opal_weak_release_literal(void *payload, void ***stack, size_t *top, size_t *cap) {
    (void)stack;
    (void)top;
    (void)cap;
    opal_unpin_address(((OpalStaticWeak *)payload)->provider);
}

OpalWeakRef *opal_weak_alloc_static_string(const char *literal) {
    if (!literal) return NULL;
    OpalStaticWeak *entry = opal_rc_alloc_tracked(sizeof(*entry), opal_weak_release_literal,
                                                  OPAL_RC_DEBUG_COUNTER_WEAK_HANDLES);
    if (!entry) return NULL;
    entry->provider = opal_pin_string_image(literal);
    entry->weak.static_string = literal;
    return &entry->weak;
}

void *opal_weak_upgrade(OpalWeakRef *weak) {
    if (!weak) return NULL;
    if (!weak->header) return (void *)weak->static_string;

    if (weak->header->refcount > 0) {
        return (void *)(weak->header + 1);
    }

    return NULL;
}

#if defined(OPAL_ENABLE_INTERNAL_TESTING)
size_t opal_rc_strong_count_for_test(const void *obj) {
    if (!obj) return 0;
    return obj_to_header_const(obj)->refcount;
}

size_t opal_rc_weak_count_for_test(const void *obj) {
    if (!obj) return 0;
    return obj_to_header_const(obj)->weak_count;
}

void opal_rc_debug_reset_counters_for_test(void) {
    for (size_t i = 0; i < OPAL_RC_DEBUG_COUNTER_KIND_COUNT; ++i) {
        if (opal_rc_debug_counters[i].live_count) abort();
    }
    memset(opal_rc_debug_counters, 0, sizeof(opal_rc_debug_counters));
    opal_test_reuse_count = 0;
}

size_t opal_rc_reuse_count_for_test(void) {
    return opal_test_reuse_count;
}

size_t opal_rc_debug_live_count_for_test(OpalRcDebugCounterKind kind) {
    if (!opal_rc_debug_counter_kind_valid(kind)) return 0;
    return opal_rc_debug_counters[kind].live_count;
}

size_t opal_rc_debug_alloc_count_for_test(OpalRcDebugCounterKind kind) {
    if (!opal_rc_debug_counter_kind_valid(kind)) return 0;
    return opal_rc_debug_counters[kind].alloc_count;
}

size_t opal_rc_debug_free_count_for_test(OpalRcDebugCounterKind kind) {
    if (!opal_rc_debug_counter_kind_valid(kind)) return 0;
    return opal_rc_debug_counters[kind].free_count;
}
#endif

void opal_weak_dec(OpalWeakRef *weak) {
    opal_rc_dec(weak);
}
