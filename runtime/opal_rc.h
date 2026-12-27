/**
 * opal_rc.h — Perceus Reference Counting Runtime for Opalescent
 *
 * Memory Layout (ABI-stable for future module imports):
 *
 *   [ OpalRcHeader (24 bytes) | payload ... ]
 *   ^                          ^
 *   header ptr                 obj ptr (returned to user)
 *
 * Header fields:
 *   refcount         (size_t, offset 0)  — strong reference count
 *   weak_count       (size_t, offset 8)  — weak reference count
 *   drop_children_fn (fn ptr, offset 16) — enqueues child RC objects onto work-list
 *
 * The header immediately precedes the payload in memory. The user-visible
 * pointer points to the payload (header + 1). This keeps the ABI stable:
 * adding fields to the header does not change the payload pointer.
 *
 * Weak references:
 *   OpalWeakRef holds a pointer to the OpalRcHeader (not the payload).
 *   opal_weak_upgrade() returns the payload pointer if refcount > 0, else NULL.
 *   The header is freed only when BOTH refcount == 0 AND weak_count == 0.
 *
 * Iterative drop:
 *   opal_rc_drop_iterative() uses a work-list (stack) to avoid recursion.
 *   Each RC type provides a drop_children_fn that enqueues its child RC
 *   objects onto the work-list. The outer loop processes them iteratively.
 *   This prevents stack overflow on deeply nested data structures.
 */

#ifndef OPAL_RC_H
#define OPAL_RC_H
#include "opal_portability.h"
#include <stddef.h>
#include <stdint.h>

/* RC object header — precedes every heap-allocated RC object in memory */
typedef struct OpalRcHeader {
    size_t refcount;
    size_t weak_count;
    /**
     * drop_children_fn — called during iterative drop to enqueue child RC
     * objects onto the work-list. Signature:
     *   obj:       pointer to the payload (header + 1)
     *   stack:     pointer to the work-list stack array pointer (may be reallocated)
     *   stack_top: current top index (in/out)
     *   stack_cap: current capacity (in/out)
     * The function should push each child RC payload pointer onto the stack.
     * Pass NULL if the object has no RC children.
     */
    void (*drop_children_fn)(void *obj, void ***stack, size_t *stack_top, size_t *stack_cap);
} OpalRcHeader;

/* RC-backed array payload header — lives inside the payload region */
typedef struct OpalArrayPayloadHeader {
    size_t len;
    size_t cap;
} OpalArrayPayloadHeader;

/* Weak reference — holds a pointer to the header (not the payload) */
typedef struct OpalWeakRef {
    OpalRcHeader *header;
    const char *static_string;
} OpalWeakRef;

/* Shared raw filesystem layout for generated-code adoption. */
typedef struct {
    int64_t size_bytes;
    int8_t is_directory;
    int8_t is_symlink;
    int64_t modified_unix_seconds;
} OpalRawFileMetadata;

typedef enum OpalRcDebugCounterKind {
    OPAL_RC_DEBUG_COUNTER_NONE = 0,
    OPAL_RC_DEBUG_COUNTER_STRINGS,
    OPAL_RC_DEBUG_COUNTER_ARRAYS,
    OPAL_RC_DEBUG_COUNTER_BYTES,
    OPAL_RC_DEBUG_COUNTER_BUILDERS,
    OPAL_RC_DEBUG_COUNTER_FILESYSTEM_OBJECTS,
    OPAL_RC_DEBUG_COUNTER_METADATA_PERMISSIONS,
    OPAL_RC_DEBUG_COUNTER_ERROR_PAYLOADS,
    OPAL_RC_DEBUG_COUNTER_RC_CHILD_ARRAYS,
    OPAL_RC_DEBUG_COUNTER_STDOUT_HANDLES,
    OPAL_RC_DEBUG_COUNTER_FRAME_CLOCKS,
    OPAL_RC_DEBUG_COUNTER_WEAK_HANDLES,
    OPAL_RC_DEBUG_COUNTER_OTHER_OBJECTS,
    OPAL_RC_DEBUG_COUNTER_KIND_COUNT
} OpalRcDebugCounterKind;

/* RC header field offsets (bytes from header start) — for codegen use */
#define OPAL_RC_REFCOUNT_OFFSET    offsetof(OpalRcHeader, refcount)
#define OPAL_RC_WEAK_COUNT_OFFSET  offsetof(OpalRcHeader, weak_count)
#define OPAL_RC_DROP_FN_OFFSET     offsetof(OpalRcHeader, drop_children_fn)
#define OPAL_RC_HEADER_SIZE        sizeof(OpalRcHeader)

/* Array payload field offsets (bytes from payload start) — for codegen use */
#define OPAL_ARRAY_LEN_OFFSET      offsetof(OpalArrayPayloadHeader, len)
#define OPAL_ARRAY_CAP_OFFSET      offsetof(OpalArrayPayloadHeader, cap)
#define OPAL_ARRAY_HEADER_SIZE     sizeof(OpalArrayPayloadHeader)

OPAL_STATIC_ASSERT(OPAL_RC_REFCOUNT_OFFSET == 0, "refcount offset must be 0");
OPAL_STATIC_ASSERT(OPAL_RC_WEAK_COUNT_OFFSET == 8, "weak_count offset must be 8");
OPAL_STATIC_ASSERT(OPAL_RC_DROP_FN_OFFSET == 16, "drop_children_fn offset must be 16");
OPAL_STATIC_ASSERT(OPAL_RC_HEADER_SIZE == 24, "OpalRcHeader size must be 24");
OPAL_STATIC_ASSERT(OPAL_ARRAY_LEN_OFFSET == 0, "array len offset must be 0");
OPAL_STATIC_ASSERT(OPAL_ARRAY_CAP_OFFSET == 8, "array cap offset must be 8");
OPAL_STATIC_ASSERT(OPAL_ARRAY_HEADER_SIZE == 16, "OpalArrayPayloadHeader size must be 16");

/**
 * opal_rc_alloc — allocate a new RC object with refcount=1, weak_count=0.
 *
 * @param payload_size      size of the payload in bytes
 * @param drop_children_fn  function to enqueue child RC objects (may be NULL)
 * @return pointer to the payload (NOT the header); NULL on allocation failure
 */
void *opal_rc_alloc(size_t payload_size,
                    void (*drop_children_fn)(void *, void ***, size_t *, size_t *));

/** Consume an old RC reference of compatible alignment, then reuse or allocate. */
void *opal_rc_alloc_reusing(void *old, size_t payload_size,
                            void (*drop_fn)(void *, void ***, size_t *, size_t *));

/**
 * opal_rc_alloc_tracked — allocate an RC object and tag it for debug counters.
 *
 * Runtime internals use this for surface-specific accounting while preserving
 * the stable payload ABI.
 */
void *opal_rc_alloc_tracked(size_t payload_size,
                            void (*drop_children_fn)(void *, void ***, size_t *, size_t *),
                            OpalRcDebugCounterKind counter_kind);

/* Private Bytes construction only. Initialize every byte before publication
 * or release the unobserved share without reading the unfinished payload. */
void *opal_std_rc_alloc_bytes_buffer(size_t size);

/* Runtime-internal string construction only. The callback may unlink the
 * allocation but never read its bytes. Initialize through the terminator
 * before publication, or release the unobserved share on interruption. */
void *opal_rc_alloc_string_buffer(size_t size,
                                  void (*unlink_string)(void *, void ***, size_t *, size_t *));

/**
 * opal_rc_reuse — reset an RC object for reuse by a new allocation.
 *
 * The caller must own the reference, have reached its last use, and know the
 * old and new payload alignments agree. Check opal_rc_can_reuse before bypassing
 * the normal release and allocation path. In the single-threaded runtime no
 * intervening operation may invalidate that check.
 *
 * If eligible, drop the old payload's children, reset the counts, install the
 * new callback, and zero the payload. Otherwise leave the object unchanged.
 *
 * @param obj              payload pointer to the reusable allocation
 * @param new_drop_fn      drop callback for the new logical object
 * @param payload_size     exact size of the old and new payloads
 */
void opal_rc_reuse(void *obj,
                   void (*new_drop_fn)(void *, void ***, size_t *, size_t *),
                   size_t payload_size);

/**
 * opal_rc_is_unique — report whether an RC object has exactly one strong owner.
 *
 * This predicate ignores weak references. It is suitable for semantic
 * uniqueness checks, but not for storage/header reuse decisions.
 *
 * @param obj  payload pointer (as returned by opal_rc_alloc)
 * @return non-zero when refcount == 1, otherwise 0
 */
int opal_rc_is_unique(const void *obj);

/**
 * opal_rc_is_reuse_eligible — report whether an RC object may be safely reused.
 *
 * Reuse eligibility is stricter than strong uniqueness: callers must not reuse
 * or move an allocation while weak references still observe its header.
 *
 * @param obj  payload pointer (as returned by opal_rc_alloc)
 * @return non-zero when refcount == 1 && weak_count == 0, otherwise 0
 */
int opal_rc_is_reuse_eligible(const void *obj);

/* Stronger lexical-owner check when later weak observation is possible. */
int opal_rc_can_end_lifetime(const void *obj);
int opal_rc_can_end_lifetime_with_snapshot(const void *obj);

/* Compiler/runtime contracts only. A visitor is a pure enumeration of strong
 * child edges via opal_rc_drop_child, never an arbitrary finalizer. Opaque
 * callbacks (the default) are never invoked by an ownership predicate. */
void opal_rc_mark_visitor(void *obj);
void opal_rc_set_leaf(void *obj, int leaf);

/** Like opal_rc_is_reuse_eligible, but the caller owns a second temporary reference. */
int opal_rc_is_reuse_eligible_with_snapshot(const void *obj);

/** Like opal_rc_is_reuse_eligible, but also checks the exact allocation size. */
int opal_rc_can_reuse(const void *obj, size_t payload_size);

/**
 * opal_rc_inc — increment the strong reference count of an RC object.
 *
 * @param obj  payload pointer (as returned by opal_rc_alloc)
 */
void opal_rc_inc(void *obj);

/**
 * opal_rc_dec — decrement the strong reference count.
 * When refcount reaches 0, triggers iterative drop.
 *
 * @param obj  payload pointer
 */
void opal_rc_dec(void *obj);

/* Each lazy initializer transfers its cache share once. Terminal teardown
 * runs after the last application or native-test callback, never on a read. */
void opal_rc_register_module_root(void *obj);
void opal_rc_release_module_roots(void);
/* Worker-local drain; never invalidates the serialized host's caches. */
void opal_rc_release_domain_roots(void);

/**
 * opal_rc_drop_iterative — iteratively drop an RC object and all its children.
 * Uses a work-list (stack) to avoid recursion. Called by opal_rc_dec when
 * refcount reaches 0.
 *
 * @param obj  payload pointer of the object to drop
 */
void opal_rc_drop_iterative(void *obj);

/**
 * opal_runtime_reset_heap_accounting — reset runtime heap allocation counters.
 *
 * This measurement tracks only Opalescent RC/array heap bytes allocated via
 * `opal_rc_alloc`, excluding process RSS and internal bookkeeping overhead.
 */
void opal_runtime_reset_heap_accounting(void);

/**
 * opal_runtime_live_heap_bytes — current live Opalescent RC/array heap bytes.
 */
size_t opal_runtime_live_heap_bytes(void);

/** Full retained allocation including private metadata; RC payloads only. */
size_t opal_std_rc_allocation_size(const void *payload);
/* Addressable extent only, excluding the header and accounting prefix. */
size_t opal_std_rc_payload_size(const void *payload);

/**
 * opal_runtime_peak_heap_bytes — peak live Opalescent RC/array heap bytes.
 */
size_t opal_runtime_peak_heap_bytes(void);

/**
 * Debug-only surface counter registry hooks for runtime internals.
 */
void opal_rc_debug_note_alloc(OpalRcDebugCounterKind kind);
void opal_rc_debug_note_free(OpalRcDebugCounterKind kind);

/**
 * opal_array_data_offset — compute the aligned byte offset of array element
 * storage from the beginning of the payload.
 *
 * The offset depends on the payload address because the enclosing RC header is
 * 24 bytes wide; callers must use the runtime helper rather than assuming a
 * compile-time constant for wide-alignment element types.
 *
 * @param array       pointer to array payload header
 * @param elem_align  required element alignment in bytes (0 treated as 1)
 * @return aligned byte offset from array payload pointer to first element
 */
size_t opal_array_data_offset(const void *array, size_t elem_align);

/**
 * Scheduler-private reservation has the ordinary allocation ABI, but requires
 * len == 0. Only the initialized prefix may be published to readers or drops.
 */
void *opal_std_array_reserve_private(size_t elem_size, size_t elem_align, size_t len, size_t cap,
                                     void (*drop_children_fn)(void *, void ***, size_t *, size_t *));

/*
 * opal_array_alloc — allocate an RC-backed array payload using opal_rc_alloc.
 *
 * The returned pointer is the start of the array payload header. The payload
 * bytes begin with `len` and `cap`, followed by aligned element storage.
 *
 * @param elem_size         element size in bytes
 * @param elem_align        required element alignment in bytes (0 treated as 1)
 * @param len               initial logical length
 * @param cap               initial capacity
 * @param drop_children_fn  array-specific RC child drop callback (may be NULL)
 * @return pointer to array payload header; NULL on allocation failure/overflow
 */
void *opal_array_alloc(size_t elem_size,
                       size_t elem_align,
                       size_t len,
                       size_t cap,
                       void (*drop_children_fn)(void *, void ***, size_t *, size_t *));

/** Consume one old array reference (same element layout), recycling it if eligible. */
void *opal_array_alloc_reusing(void *old_array,
                               size_t elem_size,
                               size_t elem_align,
                               size_t len,
                               size_t cap,
                               void (*drop_children_fn)(void *, void ***, size_t *, size_t *));

/**
 * opal_array_len — read the logical length from an array payload.
 */
size_t opal_array_len(const void *array);

/**
 * opal_array_cap — read the capacity from an array payload.
 */
size_t opal_array_cap(const void *array);

/**
 * opal_array_set_len — write the logical length field of an array payload.
 */
void opal_array_set_len(void *array, size_t len);

/**
 * opal_array_set_cap — write the capacity field of an array payload.
 */
void opal_array_set_cap(void *array, size_t cap);

/**
 * opal_array_data — get a pointer to the first array element.
 *
 * @param array       pointer to array payload header
 * @param elem_align  required element alignment in bytes (0 treated as 1)
 * @return pointer to first element storage byte
 */
void *opal_array_data(void *array, size_t elem_align);

/**
 * opal_array_data_const — const-qualified variant of opal_array_data.
 */
const void *opal_array_data_const(const void *array, size_t elem_align);

/**
 * opal_weak_alloc — create a weak reference to an existing RC object.
 * Increments the weak_count of the target object's header.
 *
 * @param strong_obj  payload pointer of the target RC object
 * @return new OpalWeakRef; NULL on allocation failure
 */
OpalWeakRef *opal_weak_alloc(void *strong_obj);

/** Observe a process-lifetime string literal without reading a nonexistent header. */
OpalWeakRef *opal_weak_alloc_static_string(const char *literal);

/** Create a weak reference to a managed string or a static literal. */
OpalWeakRef *opal_weak_alloc_string(char *value);

/* A promoted literal must not borrow its weak handle's private image pin.
 * Unlike opal_weak_upgrade, the string entry returns one owned share. */
char *opal_string_capture(char *text);
char *opal_weak_upgrade_string(OpalWeakRef *weak);

/**
 * opal_weak_upgrade — attempt to upgrade a weak reference to a strong one.
 * Returns the payload pointer if the object is still alive (refcount > 0),
 * or NULL if the object has been dropped. Does NOT increment refcount —
 * caller must call opal_rc_inc if they want to hold the reference.
 *
 * @param weak  weak reference to upgrade
 * @return payload pointer if alive, NULL if dead
 */
void *opal_weak_upgrade(OpalWeakRef *weak);

#if defined(OPAL_ENABLE_INTERNAL_TESTING)
/**
 * Test-only helpers exposing raw strong/weak counts and debug counters for
 * runtime ABI checks.
 */
size_t opal_rc_strong_count_for_test(const void *obj);
size_t opal_rc_weak_count_for_test(const void *obj);
void opal_rc_debug_reset_counters_for_test(void);
size_t opal_rc_reuse_count_for_test(void);
size_t opal_rc_debug_live_count_for_test(OpalRcDebugCounterKind kind);
size_t opal_rc_debug_alloc_count_for_test(OpalRcDebugCounterKind kind);
size_t opal_rc_debug_free_count_for_test(OpalRcDebugCounterKind kind);

/**
 * Test-only allocation fault injection. Arming fails exactly the next runtime
 * malloc, calloc, or realloc routed through opal_test_alloc.h; reset cancels
 * a pending failure. These helpers are unavailable in production builds.
 */
void opal_test_fail_next_allocation_for_test(void);
void opal_test_reset_allocation_failure_for_test(void);
void *opal_test_malloc_for_test(size_t size);
void *opal_test_calloc_for_test(size_t count, size_t size);
void *opal_test_realloc_for_test(void *ptr, size_t size);
#endif

/**
 * opal_rc_drop_child — enqueue one owned child reference during iterative drop.
 *
 * The work-list decrements the count when it processes the reference. Queue one
 * entry per owned edge even when the same child occurs more than once.
 */
void opal_rc_drop_child(void *obj,
                        void ***stack,
                        size_t *stack_top,
                        size_t *stack_cap);

/**
 * opal_weak_dec — release a weak reference.
 * Decrements weak_count. If both refcount == 0 and weak_count == 0,
 * frees the header memory.
 *
 * @param weak  one owned reference to the weak handle
 */
void opal_weak_dec(OpalWeakRef *weak);

#endif /* OPAL_RC_H */
