/* Only immutable backing crosses domains. Each view owns an ordinary local
 * RC header, with an opaque finalizer (never a read-only child visitor). */
#ifndef OPAL_SHARED_BYTES_H
#define OPAL_SHARED_BYTES_H

#ifndef OPAL_BYTES_TYPE_DEFINED
typedef struct OpalBytes { size_t length; uint8_t *data; } OpalBytes;
#define OPAL_BYTES_TYPE_DEFINED 1
#endif

#if OPAL_WINDOWS
typedef volatile LONG64 OpalSharedCount;
static int64_t opal_shared_add(OpalSharedCount *count, int64_t delta) {
    return InterlockedExchangeAdd64(count, delta);
}
#else
typedef _Atomic int64_t OpalSharedCount;
static int64_t opal_shared_add(OpalSharedCount *count, int64_t delta) {
    return atomic_fetch_add_explicit(count, delta, memory_order_acq_rel);
}
#endif

typedef struct {
    OpalSharedCount references;
    size_t length;
    uint8_t data[];
} OpalSharedBuffer;

typedef struct {
    OpalBytes local;
    OpalSharedBuffer *backing;
} OpalByteView;

/* Count the actual backing once, independently of packet reservations.
 * The charge survives owner cancellation while any imported view lives. */
static OpalSharedCount opal_shared_live;
int64_t opal_shared_charge(void) { return opal_shared_add(&opal_shared_live, 0); }

static OpalSharedBuffer *opal_shared_retain(OpalSharedBuffer *buffer) {
    int64_t prior = opal_shared_add(&buffer->references, 1);
    if (prior <= 0 || prior == INT64_MAX) abort();
    return buffer;
}

static void opal_shared_release(OpalSharedBuffer *buffer) {
    if (!buffer) return;
    int64_t prior = opal_shared_add(&buffer->references, -1);
    if (prior <= 0) abort();
    if (prior == 1) {
        if (opal_shared_add(&opal_shared_live, -(int64_t)buffer->length) < (int64_t)buffer->length) abort();
        free(buffer);
    }
}

static void opal_shared_finalize(void *object, void ***stack, size_t *top, size_t *capacity) {
    (void)stack; (void)top; (void)capacity;
    OpalByteView *view = object;
    opal_shared_release(view->backing);
}

/* Only inspect the extended payload when the local RC header proves that
 * this is our own view. Ordinary buffers retain their original layout. */
static OpalSharedBuffer *opal_shared_backing(const OpalBytes *value) {
    const OpalRcHeader *header = (const OpalRcHeader *)value - 1;
    if (header->drop_children_fn != opal_shared_finalize) return NULL;
    return ((const OpalByteView *)value)->backing;
}

/* Backing allocation in addition to the local RC view, never its octets twice. */
static inline size_t opal_shared_backing_size(const OpalBytes *value) {
    const OpalSharedBuffer *backing = opal_shared_backing(value);
    return backing ? sizeof(*backing) + backing->length : 0;
}

/* Takes an owned raw reference. Never reuse another domain's wrapper. */
static OpalBytes *opal_shared_view(OpalSharedBuffer *buffer) {
    OpalByteView *view = opal_rc_alloc_tracked(sizeof(*view), opal_shared_finalize,
                                               OPAL_RC_DEBUG_COUNTER_BYTES);
    if (!view) abort();
    view->backing = buffer;
    view->local.length = buffer->length;
    view->local.data = buffer->length ? buffer->data : NULL;
    return &view->local;
}

OpalBytes *opal_std_share_bytes_chunked(OpalBytes *value, int32_t (*poll)(void)) {
    OpalSharedBuffer *existing = opal_shared_backing(value);
    if (existing) return opal_shared_view(opal_shared_retain(existing));
    size_t length = value->length;
    if (length > SIZE_MAX - sizeof(OpalSharedBuffer) || length > INT64_MAX) abort();
    OpalSharedBuffer *buffer = malloc(sizeof(*buffer) + length);
    if (!buffer) abort();
#if OPAL_WINDOWS
    buffer->references = 1;
#else
    atomic_init(&buffer->references, 1);
#endif
    buffer->length = length;
    if (opal_shared_add(&opal_shared_live, (int64_t)length) > INT64_MAX - (int64_t)length) abort();
    for (size_t offset = 0; offset < length;) {
        if (poll && poll()) {
            opal_shared_release(buffer);
            return NULL;
        }
        size_t remaining = length - offset;
        size_t step = remaining < 16384 ? remaining : 16384;
        memcpy(buffer->data + offset, value->data + offset, step);
        offset += step;
    }
    return opal_shared_view(buffer);
}

OpalBytes *opal_std_share_bytes(OpalBytes *value) {
    return opal_std_share_bytes_chunked(value, NULL);
}

/* A private copy is fully initialized before it is visible to generated
 * code. Partial imports can therefore be retired as one opaque RC root. */
static OpalBytes *opal_work_bytes_new(size_t length) {
    if (length > SIZE_MAX - sizeof(OpalBytes)) abort();
    OpalBytes *value = opal_std_rc_alloc_bytes_buffer(sizeof(*value) + length);
    if (!value) abort();
    value->length = length;
    value->data = length ? (uint8_t *)(value + 1) : NULL;
    return value;
}
#endif
