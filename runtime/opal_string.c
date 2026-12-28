#include "opal_portability.h"
#include "opal_rc.h"
#include "opal_module_pin.h"
#include <float.h>
#include <limits.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <inttypes.h>

#if defined(OPAL_ENABLE_INTERNAL_TESTING)
#define malloc(size) opal_test_malloc_for_test(size)
#define calloc(count, size) opal_test_calloc_for_test(count, size)
#define realloc(ptr, size) opal_test_realloc_for_test(ptr, size)
#endif

uint64_t opal_runtime_string_index_span_start = 0u;
uint64_t opal_runtime_string_index_span_len = 0u;
const char* opal_runtime_string_index_source_path = NULL;
const char* opal_runtime_string_index_source_text = NULL;
void opal_array_bounds_error(uint64_t index, uint64_t length);

/* String pointers cross the C ABI as plain NUL-terminated text, so static and
 * external strings also reach the ownership hooks. The registry tells them
 * which pointers have an RC header; it does not keep its own reference count. */
typedef struct OpalManagedStringEntry {
    char* value;
    size_t size;
    struct OpalManagedStringEntry *child[4];
    void *metadata;
    void (*drop_metadata)(void*, void***, size_t*, size_t*);
} OpalManagedStringEntry;

/* A digital search tree never moves the live heap during allocation or
 * rollback. The reversible address mix retains every bit, even for foreign
 * unaligned pointers. Eight root bits and two per descent bound any path
 * to 29 nodes on 64-bit targets. Never dereference an unknown pointer. */
/* Error metadata lives on these entries, in the same domain as the
 * identity string. Only exported text bytes may cross the worker queue. */
static OPAL_THREAD_LOCAL OpalManagedStringEntry *string_roots[256];
static OPAL_THREAD_LOCAL size_t registered_string_count;

static OpalManagedStringEntry **opal_string_find_slot(const char *value) {
    uint64_t key = (uintptr_t)value;
    key ^= key >> 16;
    key *= UINT64_C(0x9e3779b97f4a7c15);
    key ^= key >> 32;
    OpalManagedStringEntry **slot = &string_roots[key & 255];
    key >>= 8;
    while (*slot && (*slot)->value != value) {
        slot = &(*slot)->child[key & 3];
        key >>= 2;
    }
    return slot;
}

static void opal_string_insert(OpalManagedStringEntry *entry) {
    for (unsigned i = 0; i < 4; ++i) entry->child[i] = NULL;
    *opal_string_find_slot(entry->value) = entry;
}

/* Every descendant shares the removed node's path. Detach a leaf before
 * adopting the old children, including when that leaf is a direct child. */
static void opal_string_unlink(OpalManagedStringEntry **slot) {
    OpalManagedStringEntry *entry = *slot;
    OpalManagedStringEntry **leaf = slot;
    for (;;) {
        unsigned i = 0;
        while (i < 4 && !(*leaf)->child[i]) ++i;
        if (i == 4) break;
        leaf = &(*leaf)->child[i];
    }
    OpalManagedStringEntry *replacement = *leaf;
    *leaf = NULL;
    if (leaf == slot) return;
    for (unsigned i = 0; i < 4; ++i) replacement->child[i] = entry->child[i];
    *slot = replacement;
}

void opal_string_set_metadata(char *value, void *metadata,
                              void (*drop)(void*, void***, size_t*, size_t*)) {
    OpalManagedStringEntry *entry = *opal_string_find_slot(value);
    if (!entry || entry->metadata || !drop) abort();
    opal_rc_set_leaf(value, 0);
    entry->metadata = metadata;
    entry->drop_metadata = drop;
}

void *opal_string_metadata(const char *value) {
    OpalManagedStringEntry *entry = *opal_string_find_slot(value);
    return entry ? entry->metadata : NULL;
}

static void opal_string_drop_payload(void* value, void*** stack, size_t* top, size_t* cap) {
    OpalManagedStringEntry** slot = opal_string_find_slot(value);
    OpalManagedStringEntry* entry = *slot;
    if (entry) {
        opal_string_unlink(slot);
        if (entry->drop_metadata) entry->drop_metadata(entry->metadata, stack, top, cap);
        free(entry);
        --registered_string_count;
    }
}

static char *opal_string_allocate(uint64_t size, int clear_payload) {
    if (size > SIZE_MAX) return NULL;
    OpalManagedStringEntry* entry = (OpalManagedStringEntry*)malloc(sizeof(*entry));
    if (!entry) return NULL;

    char *value = clear_payload
        ? opal_rc_alloc_tracked((size_t)size, opal_string_drop_payload, OPAL_RC_DEBUG_COUNTER_STRINGS)
        : opal_rc_alloc_string_buffer((size_t)size, opal_string_drop_payload);
    if (!value) {
        free(entry);
        return NULL;
    }
    opal_rc_set_leaf(value, 1);
    entry->metadata = NULL;
    entry->drop_metadata = NULL;
    entry->value = value;
    entry->size = (size_t)size;
    opal_string_insert(entry);
    ++registered_string_count;
    return value;
}

char* opal_string_alloc(uint64_t size) {
    return opal_string_allocate(size, 1);
}

char *opal_std_string_alloc_private(uint64_t size) {
    return opal_string_allocate(size, 0);
}

char* opal_string_realloc(char* value, uint64_t size) {
    if (size > SIZE_MAX) return NULL;
    if (!value) return opal_string_alloc(size);

    const OpalManagedStringEntry* entry = *opal_string_find_slot(value);
    if (!entry) return (char*)realloc(value, (size_t)size);

    /* An allocation and its header must not move under a strong or weak alias. */
    char* resized = opal_string_alloc(size);
    if (!resized) return NULL;
    size_t copy_size = entry->size < (size_t)size ? entry->size : (size_t)size;
    memcpy(resized, value, copy_size);
    opal_rc_dec(value);
    return resized;
}

static char* adopt_raw_string(char* value, OpalRcDebugCounterKind raw_kind) {
    if (!value || *opal_string_find_slot(value)) return value;

    size_t size = strlen(value) + 1;
    char* adopted = opal_string_alloc(size);
    if (!adopted) {
        fprintf(stderr, "Runtime error: out of memory while adopting string\n");
        exit(1);
    }
    memcpy(adopted, value, size);
    opal_rc_debug_note_free(raw_kind);
    free(value);
    return adopted;
}

char* opal_string_adopt(char* value) {
    return adopt_raw_string(value, OPAL_RC_DEBUG_COUNTER_STRINGS);
}

char* opal_adopt_fs_error(char* error) {
    return adopt_raw_string(error, OPAL_RC_DEBUG_COUNTER_ERROR_PAYLOADS);
}

char* opal_string_retain(char* value) {
    if (value && *opal_string_find_slot(value)) opal_rc_inc(value);
    return value;
}

void opal_string_release(char* value) {
    if (value && *opal_string_find_slot(value)) opal_rc_dec(value);
}

size_t opal_string_capacity(const char *value) {
    OpalManagedStringEntry *entry = *opal_string_find_slot(value);
    return entry ? entry->size : 0;
}

int opal_string_is_reuse_eligible(const char* value) {
    OpalManagedStringEntry *entry = *opal_string_find_slot(value);
    return entry && !entry->metadata && opal_rc_is_reuse_eligible(value);
}

char* opal_string_alloc_reusing(char* old_value, uint64_t size) {
    if (!old_value) return opal_string_alloc(size);
    OpalManagedStringEntry** slot = opal_string_find_slot(old_value);
    OpalManagedStringEntry* entry = *slot;
    if (entry && !entry->metadata && size <= SIZE_MAX && opal_rc_can_reuse(old_value, (size_t)size)) {
        /* The string's current drop callback would unlink/free the registry
         * entry. Keep that entry for the new string as well as its payload. */
        opal_string_unlink(slot);
        opal_rc_reuse(old_value, opal_string_drop_payload, (size_t)size);
        opal_rc_set_leaf(old_value, 1);
        opal_string_insert(entry);
        return old_value;
    }
    if (entry) opal_rc_dec(old_value);
    return opal_string_alloc(size);
}

OpalWeakRef* opal_weak_alloc_string(char* value) {
    if (value && *opal_string_find_slot(value)) return opal_weak_alloc(value);
    return opal_weak_alloc_static_string(value);
}

/* An escaping closure may outlive both its creator and the module that
 * supplied a literal. Its payload must contain independent storage. */
/* Transfer an already owned share into an aggregate. The payload may
 * survive its creator's module, including through arbitrary nesting. */
char *opal_string_move_to_heap(char *text) {
    if (!text || *opal_string_find_slot(text)) return text;
    void *provider = opal_pin_string_image(text);
    if (!provider) return text;
    size_t size = strlen(text) + 1;
    char *owned = opal_string_alloc(size);
    if (!owned) abort();
    memcpy(owned, text, size);
    opal_unpin_address(provider);
    return owned;
}

/* A captured borrow, unlike an aggregate transfer, needs a new share. */
char *opal_string_capture(char *text) {
    return opal_string_move_to_heap(opal_string_retain(text));
}

/* The provider is pinned until the caller releases the weak handle. Copy
 * only unloadable literals while that pin is live. Managed strings keep
 * their identity and reuse constraints; permanent literals remain static. */
char *opal_weak_upgrade_string(OpalWeakRef *weak) {
    char *text = opal_weak_upgrade(weak);
    return opal_string_capture(text);
}

void opal_string_register_module_root(char *value) {
    if (value && *opal_string_find_slot(value)) opal_rc_register_module_root(value);
}

void opal_string_drop_child(char* value, void*** stack, size_t* top, size_t* cap) {
    if (value && *opal_string_find_slot(value)) opal_rc_drop_child(value, stack, top, cap);
}

void opal_string_array_free(char** values) {
    if (!values) {
        return;
    }
    opal_rc_debug_note_free(OPAL_RC_DEBUG_COUNTER_RC_CHILD_ARRAYS);
    free(values);
}

char* int8_to_string(int8_t value) {
    int len = snprintf(NULL, 0, "%d", (int)value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%d", (int)value);
    return buf;
}

char* int16_to_string(int16_t value) {
    int len = snprintf(NULL, 0, "%d", (int)value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%d", (int)value);
    return buf;
}

char* int32_to_string(int32_t value) {
    int len = snprintf(NULL, 0, "%d", value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%d", value);
    return buf;
}

char* int64_to_string(int64_t value) {
    int len = snprintf(NULL, 0, "%" PRId64, value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%" PRId64, value);
    return buf;
}

char* uint8_to_string(uint8_t value) {
    int len = snprintf(NULL, 0, "%u", (unsigned)value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%u", (unsigned)value);
    return buf;
}

char* uint16_to_string(uint16_t value) {
    int len = snprintf(NULL, 0, "%u", (unsigned)value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%u", (unsigned)value);
    return buf;
}

char* uint32_to_string(uint32_t value) {
    int len = snprintf(NULL, 0, "%u", value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%u", value);
    return buf;
}

char* uint64_to_string(uint64_t value) {
    int len = snprintf(NULL, 0, "%" PRIu64, value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%" PRIu64, value);
    return buf;
}

char* float32_to_string(float value) {
    int len = snprintf(NULL, 0, "%g", (double)value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%g", (double)value);
    return buf;
}

char* float64_to_string(double value) {
    int len = snprintf(NULL, 0, "%g", value);
    char* buf = (char*)opal_string_alloc(len + 1);
    if (!buf) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    snprintf(buf, len + 1, "%g", value);
    return buf;
}

typedef struct OpalStringBuilder {
    char* buffer;
    size_t length;
    size_t capacity;
    int finished;
} OpalStringBuilder;

typedef struct { void* value; const char* error; } StringBuilderVoidResult;
typedef struct { char* value; const char* error; } StringBuilderStringResult;
typedef struct { char* value; int64_t used_cells; const char* error; } FsStringInt64Result;
#ifndef OPAL_PARSE_RESULT_I64_DEFINED
typedef struct { int64_t value; const char* error; } ParseResultI64;
#define OPAL_PARSE_RESULT_I64_DEFINED 1
#endif
#ifndef OPAL_FS_STRING_RESULT_DEFINED
typedef struct { char* value; const char* error; } FsStringResult;
#define OPAL_FS_STRING_RESULT_DEFINED 1
#endif
#ifndef OPAL_FS_STRING_ARRAY_RESULT_DEFINED
typedef struct { char** value; int64_t count; const char* error; } FsStringArrayResult;
typedef struct { void *value; const char *error; } OpalSplitResult;
#define OPAL_FS_STRING_ARRAY_RESULT_DEFINED 1
#endif
#ifndef OPAL_FS_STRING_RESULT_TYPES_DEFINED
#define OPAL_FS_STRING_RESULT_TYPES_DEFINED 1
#endif

#if defined(OPAL_ENABLE_INTERNAL_TESTING)
void opal_string_builder_set_length_for_test(OpalStringBuilder* builder, size_t length) {
    if (builder) {
        builder->length = length;
    }
}
#endif

static char* opal_string_duplicate_or_die(const char* source) {
    const char* safe_source = source ? source : "";
    size_t length = strlen(safe_source);
    char* copy = opal_string_alloc(length + 1u);
    if (!copy) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    memcpy(copy, safe_source, length + 1u);
    return copy;
}

static char* opal_string_duplicate(const char* source) {
    const char* safe_source = source ? source : "";
    size_t length = strlen(safe_source);
    char* copy = opal_string_alloc(length + 1u);
    if (!copy) {
        return NULL;
    }
    memcpy(copy, safe_source, length + 1u);
    return copy;
}

static void opal_drop_builder(void* obj, void*** stack, size_t* top, size_t* cap) {
    OpalStringBuilder* builder = obj;
    opal_string_drop_child(builder->buffer, stack, top, cap);
}

static const char* string_builder_ensure_capacity(OpalStringBuilder* builder, size_t required) {
    if (required <= builder->capacity) {
        return NULL;
    }

    size_t new_capacity = builder->capacity == 0 ? 16u : builder->capacity;
    while (new_capacity < required) {
        if (new_capacity > (SIZE_MAX / 2u)) {
            new_capacity = required;
            break;
        }
        new_capacity *= 2u;
    }

    char* resized = opal_string_realloc(builder->buffer, new_capacity);
    if (!resized) {
        return "AllocationFailureError";
    }

    builder->buffer = resized;
    builder->capacity = new_capacity;
    return NULL;
}

char* bool_to_string(int8_t value) {
    return opal_string_duplicate_or_die(value ? "true" : "false");
}

static int opal_utf8_is_scalar_start(unsigned char byte) {
    return (byte & 0xC0u) != 0x80u;
}

static int64_t opal_utf8_scalar_index_from_ptr(const char* value, const char* target) {
    int64_t index = 0;
    const unsigned char* cursor = (const unsigned char*)value;
    const unsigned char* end = (const unsigned char*)target;
    while (cursor < end && *cursor != '\0') {
        if (opal_utf8_is_scalar_start(*cursor)) {
            index++;
        }
        cursor++;
    }
    return index;
}

static int opal_utf8_decode_scalar(const unsigned char* cursor, uint32_t* codepoint, size_t* scalar_len) {
    if (!cursor || !codepoint || !scalar_len) {
        return 0;
    }
    if (cursor[0] < 0x80u) {
        *codepoint = cursor[0];
        *scalar_len = 1u;
        return 1;
    }
    /* Unvalidated C strings (notably argv) may end inside a scalar. Read
     * each continuation only after proving the preceding byte wasn't NUL. */
    const unsigned char lead = cursor[0];
    if (lead < 0xC2u || lead > 0xF4u) return 0;
    const size_t width = lead < 0xE0u ? 2u : lead < 0xF0u ? 3u : 4u;
    uint32_t scalar = lead & (0x7Fu >> width);
    for (size_t i = 1; i < width; ++i) {
        const unsigned char next = cursor[i];
        if ((next & 0xC0u) != 0x80u) return 0;
        scalar = (scalar << 6) | (next & 0x3Fu);
    }
    if ((width == 3 && scalar < 0x800u) || (width == 4 && scalar < 0x10000u) ||
        (scalar >= 0xD800u && scalar <= 0xDFFFu) || scalar > 0x10FFFFu) return 0;
    *codepoint = scalar;
    *scalar_len = width;
    return 1;
}

static int opal_is_unicode_white_space(uint32_t codepoint) {
    switch (codepoint) {
        case 0x0009u:
        case 0x000Au:
        case 0x000Bu:
        case 0x000Cu:
        case 0x000Du:
        case 0x0020u:
        case 0x0085u:
        case 0x00A0u:
        case 0x1680u:
        case 0x2000u:
        case 0x2001u:
        case 0x2002u:
        case 0x2003u:
        case 0x2004u:
        case 0x2005u:
        case 0x2006u:
        case 0x2007u:
        case 0x2008u:
        case 0x2009u:
        case 0x200Au:
        case 0x2028u:
        case 0x2029u:
        case 0x202Fu:
        case 0x205Fu:
        case 0x3000u:
            return 1;
        default:
            return 0;
    }
}

int64_t string_length(const char* value) {
    if (!value) { fprintf(stderr, "Runtime error: string_length called with NULL string pointer\n"); exit(1); }
    int64_t length = 0;
    const unsigned char* cursor = (const unsigned char*)value;
    while (*cursor != '\0') {
        if (opal_utf8_is_scalar_start(*cursor)) {
            length++;
        }
        cursor++;
    }
    return length;
}

/* Callback markers can be emitted even where an unrelated source helper
 * has the unqualified spelling string_length. Use a reserved ABI there. */
int64_t opal_std_scalar_count(const char *value) {
    return string_length(value);
}

/* Only generated cancellable callers supply the poll. No allocation or
 * pointer escapes this scan; a stopped count is never consumed by the caller.
 * Chunk by bytes, not scalars, so even continuation runs are bounded. */
enum { OPAL_SCALAR_SCAN_BYTES = 32 };

int32_t opal_std_string_compare_chunked(const char *left, const char *right, int32_t (*poll)(void)) {
    for (;;) {
        if (poll()) return 0; /* Generated callers check stop before using the result. */
        for (unsigned i = 0; i < OPAL_SCALAR_SCAN_BYTES; ++i) {
            unsigned char a = (unsigned char)*left++, b = (unsigned char)*right++;
            if (a != b || !a) return (int32_t)a - (int32_t)b;
        }
    }
}

typedef struct { char *bytes; size_t size, limit; } OpalInterpolation;

static bool opal_interpolation_append(OpalInterpolation *out, const char *text, size_t size) {
    if (size > out->limit - out->size) return false;
    if (out->bytes) memcpy(out->bytes + out->size, text, size);
    out->size += size;
    return true;
}

/* Match the compiler's closed set of interpolation specifiers. Only scalar
 * numbers go to libc; literal spans and %s are sized and copied in chunks. */
static bool opal_interpolation_pass(OpalInterpolation *out, const char *format,
    va_list *args, int32_t (*poll)(void)) {
    while (*format) {
        if (poll()) return false;
        if (*format != '%') {
            size_t length = 1;
            while (length < OPAL_SCALAR_SCAN_BYTES && format[length] && format[length] != '%') ++length;
            if (!opal_interpolation_append(out, format, length)) return false;
            format += length;
            continue;
        }
        ++format;
        if (*format == '%') {
            if (!opal_interpolation_append(out, format++, 1)) return false;
            continue;
        }
        if (*format == 's') {
            ++format;
            const char *text = va_arg(*args, const char *);
            while (*text) {
                if (poll()) return false;
                size_t length = strnlen(text, OPAL_SCALAR_SCAN_BYTES);
                if (!opal_interpolation_append(out, text, length)) return false;
                text += length;
            }
            continue;
        }
        /* %f has fixed precision; even the largest double needs at most
         * DBL_MAX_10_EXP + 1 integral digits. Leave space for sign, decimal
         * separator, six fractional digits and terminator. */
        char number[DBL_MAX_10_EXP + MB_LEN_MAX + 10];
        int length;
        if (*format == 'd') {
            ++format;
            length = snprintf(number, sizeof(number), "%d", va_arg(*args, int));
        } else if (*format == 'f') {
            ++format;
            length = snprintf(number, sizeof(number), "%f", va_arg(*args, double));
        } else if (format[0] == 'l' && format[1] == 'l' && format[2] == 'd') {
            format += 3;
            length = snprintf(number, sizeof(number), "%lld", va_arg(*args, long long));
        } else abort();
        if (length < 0 || (size_t)length >= sizeof(number) ||
            !opal_interpolation_append(out, number, (size_t)length)) return false;
    }
    return true;
}

char *opal_std_string_interpolate_chunked(const char *format, int32_t (*poll)(void), ...) {
    OpalInterpolation measured = {.limit = SIZE_MAX - 1};
    va_list args;
    va_start(args, poll);
    bool ok = opal_interpolation_pass(&measured, format, &args, poll);
    va_end(args);
    if (!ok) return NULL;
    /* Clearing or recycling a buffer can touch the entire output without
     * checking stop. Uninitialized storage stays private until finished. */
    char *bytes = opal_std_string_alloc_private(measured.size + 1);
    if (!bytes) return NULL;
    OpalInterpolation output = {.bytes = bytes, .limit = measured.size};
    va_start(args, poll);
    ok = opal_interpolation_pass(&output, format, &args, poll);
    va_end(args);
    if (!ok || output.size != measured.size) {
        opal_string_release(bytes);
        return NULL;
    }
    bytes[output.size] = '\0';
    return bytes;
}

int64_t opal_std_string_length_chunked(const char *value, int32_t (*poll)(void)) {
    if (!value) return string_length(value);
    const unsigned char *cursor = (const unsigned char *)value;
    int64_t length = 0;
    while (*cursor) {
        if (poll()) return 0;
        for (unsigned i = 0; i < OPAL_SCALAR_SCAN_BYTES && *cursor; ++i) {
            if (opal_utf8_is_scalar_start(*cursor++)) ++length;
        }
    }
    return length;
}

static char *opal_copy_scalar(const unsigned char *start, const unsigned char *end) {
    size_t scalar_length = (size_t)(end - start);
    char* result = (char*)opal_string_alloc(scalar_length + 1u);
    if (!result) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    memcpy(result, start, scalar_length);
    result[scalar_length] = '\0';
    return result;
}

/* Only reached after the generated bounds check. Seek without recounting;
 * allocate after the final poll so a stopped operation owns no new share. */
char *opal_std_string_index_chunked(const char *value, int64_t index, int32_t (*poll)(void)) {
    const unsigned char *cursor = (const unsigned char *)value;
    const unsigned char *start = NULL;
    while (*cursor) {
        if (poll()) return NULL;
        for (unsigned i = 0; i < OPAL_SCALAR_SCAN_BYTES && *cursor; ++i, ++cursor) {
            if (!opal_utf8_is_scalar_start(*cursor)) continue;
            if (start) return opal_copy_scalar(start, cursor);
            if (index-- == 0) start = cursor;
        }
    }
    if (!start) abort();
    return opal_copy_scalar(start, cursor);
}

char* string_index(const char* value, int64_t index) {
    if (!value) { fprintf(stderr, "Runtime error: string_index called with NULL string pointer\n"); exit(1); }

    int64_t length = string_length(value);
    if (index < 0 || index >= length) {
        opal_array_bounds_error(index < 0 ? 0u : (uint64_t)index, (uint64_t)length);
    }

    const unsigned char* cursor = (const unsigned char*)value;
    const unsigned char* start = NULL;
    const unsigned char* end = NULL;
    int64_t current_index = 0;
    while (*cursor != '\0') {
        if ((*cursor & 0xC0u) != 0x80u) {
            if (current_index == index) {
                start = cursor;
                end = cursor + 1;
                while (*end != '\0' && (*end & 0xC0u) == 0x80u) {
                    end++;
                }
                break;
            }
            current_index++;
        }
        cursor++;
    }

    if (!start || !end) {
        opal_array_bounds_error((uint64_t)index, (uint64_t)length);
    }

    return opal_copy_scalar(start, end);
}

int64_t string_find_index_or(const char* value, const char* search_text, int64_t fallback_index) {
    if (!value) { fprintf(stderr, "Runtime error: string_find_index_or called with NULL string pointer\n"); exit(1); }
    if (!search_text || search_text[0] == '\0') {
        return fallback_index;
    }

    const size_t needle_length = strlen(search_text);
    const unsigned char* cursor = (const unsigned char*)value;
    while (*cursor != '\0') {
        if (opal_utf8_is_scalar_start(*cursor)
            && strncmp((const char*)cursor, search_text, needle_length) == 0) {
            return opal_utf8_scalar_index_from_ptr(value, (const char*)cursor);
        }
        cursor++;
    }

    return fallback_index;
}

ParseResultI64 string_find_last_index_of_text(const char* value, const char* search_text) {
    ParseResultI64 result = { 0, NULL };
    if (!value) { fprintf(stderr, "Runtime error: string_find_last_index_of_text called with NULL string pointer\n"); exit(1); }
    if (!search_text || search_text[0] == '\0') {
        result.error = "StringEmptySearchTextError";
        return result;
    }

    const size_t needle_length = strlen(search_text);
    const unsigned char* cursor = (const unsigned char*)value;
    const char* last_match = NULL;
    while (*cursor != '\0') {
        if (opal_utf8_is_scalar_start(*cursor)
            && strncmp((const char*)cursor, search_text, needle_length) == 0) {
            last_match = (const char*)cursor;
        }
        cursor++;
    }

    if (!last_match) {
        result.error = "StringPatternNotFoundError";
        return result;
    }

    result.value = opal_utf8_scalar_index_from_ptr(value, last_match);
    return result;
}

int64_t opal_std_string_array_find_index_or(const void *values, const char *value, int64_t fallback) {
    size_t count = opal_array_len(values);
    if (!count) return fallback;
    const char *const *items = opal_array_data_const(values, _Alignof(char *));
    for (size_t i = 0; i < count; ++i) {
        if (strcmp(items[i], value) == 0) return (int64_t)i;
    }
    return fallback;
}

_Bool opal_std_string_array_contains(const void *values, const char *value) {
    return opal_std_string_array_find_index_or(values, value, -1) >= 0;
}

// A valid UTF-8 needle cannot start inside a continuation sequence.
_Bool opal_std_string_starts_with(const char *text, const char *prefix) {
    return strncmp(text, prefix, strlen(prefix)) == 0;
}

_Bool opal_std_string_ends_with(const char *text, const char *suffix) {
    size_t size = strlen(text), tail = strlen(suffix);
    return size >= tail && memcmp(text + (size - tail), suffix, tail) == 0;
}

_Bool opal_std_string_contains(const char *text, const char *needle) {
    return *needle && strstr(text, needle) != NULL;
}

int64_t opal_std_string_count(const char *text, const char *needle) {
    size_t step = strlen(needle);
    if (!step) return 0;
    int64_t count = 0;
    while ((text = strstr(text, needle)) != NULL) {
        ++count;
        text += step;
    }
    return count;
}

int64_t opal_std_string_find_last_index_or(const char *text, const char *needle, int64_t fallback) {
    ParseResultI64 found = string_find_last_index_of_text(text, needle);
    return found.error ? fallback : found.value;
}

static unsigned char opal_ascii_lower(unsigned char c) {
    return c >= 'A' && c <= 'Z' ? c + ('a' - 'A') : c;
}

_Bool opal_std_string_is_ascii(const char *text) {
    for (; *text; ++text) if ((unsigned char)*text >= 128) return 0;
    return 1;
}

_Bool opal_std_string_is_ascii_letter(const char *text) {
    unsigned char c = opal_ascii_lower((unsigned char)*text);
    return c >= 'a' && c <= 'z' && !text[1];
}

#include "opal_unicode_letters.h"

_Bool opal_std_string_is_unicode_letter(const char *text) {
    const unsigned char *p = (const unsigned char *)text;
    if (*p < 0x80) return opal_std_string_is_ascii_letter(text);
    if (*p < 0xC2 || *p > 0xF4) return 0;
    size_t width = *p < 0xE0 ? 2 : *p < 0xF0 ? 3 : 4;
    for (size_t i = 1; i < width; ++i)
        if ((p[i] & 0xC0) != 0x80) return 0;
    if (p[width] || (*p == 0xE0 && p[1] < 0xA0) || (*p == 0xF0 && p[1] < 0x90)) return 0;
    uint32_t scalar;
    size_t bytes;
    if (!opal_utf8_decode_scalar(p, &scalar, &bytes)) return 0;
    size_t low = 0, high = sizeof opal_letter_ranges / sizeof opal_letter_ranges[0];
    while (low < high) {
        size_t mid = low + (high - low) / 2;
        if (scalar < opal_letter_ranges[mid].first) high = mid;
        else if (scalar > opal_letter_ranges[mid].last) low = mid + 1;
        else return 1;
    }
    return 0;
}

_Bool opal_std_string_is_ascii_digit(const char *text) {
    return *text >= '0' && *text <= '9' && !text[1];
}

_Bool opal_std_string_is_ascii_digits(const char *text) {
    if (!*text) return 0;
    for (; *text; ++text) if (*text < '0' || *text > '9') return 0;
    return 1;
}

_Bool opal_std_string_equals_ignoring_ascii_case(const char *left, const char *right) {
    while (*left && opal_ascii_lower(*left) == opal_ascii_lower(*right)) {
        ++left;
        ++right;
    }
    return *left == *right;
}

static void drop_split_lines(void *array, void ***stack, size_t *top, size_t *capacity) {
    char **lines = opal_array_data(array, _Alignof(char *));
    const size_t count = opal_array_len(array);
    for (size_t i = 0; i < count; ++i)
        opal_string_drop_child(lines[i], stack, top, capacity);
}

FsStringArrayResult string_split_lines(const char* value) {
    FsStringArrayResult r;
    r.value = NULL;
    r.count = 0;
    r.error = NULL;

    if (!value) { fprintf(stderr, "Runtime error: string_split_lines called with NULL string pointer\n"); exit(1); }
    if (value[0] == '\0') {
        return r;
    }

    size_t length = strlen(value);
    size_t line_count = 0u;
    size_t start = 0u;
    size_t index = 0u;
    while (index < length) {
        if (value[index] == '\n') {
            line_count++;
            index++;
            start = index;
            continue;
        }
        if (value[index] == '\r') {
            line_count++;
            index++;
            if (index < length && value[index] == '\n') {
                index++;
            }
            start = index;
            continue;
        }
        index++;
    }
    if (start < length) {
        line_count++;
    }
    if (line_count == 0u) {
        return r;
    }
    if (line_count > (size_t)INT64_MAX) {
        r.error = "AllocationFailureError";
        return r;
    }

    char** lines = (char**)calloc(line_count, sizeof(char*));
    if (!lines) {
        r.error = "AllocationFailureError";
        return r;
    }
    opal_rc_debug_note_alloc(OPAL_RC_DEBUG_COUNTER_RC_CHILD_ARRAYS);

    size_t out = 0u;
    start = 0u;
    index = 0u;
    while (index < length) {
        if (value[index] == '\n' || value[index] == '\r') {
            size_t segment_len = index - start;
            char* segment = (char*)opal_string_alloc(segment_len + 1u);
            if (!segment) {
                for (size_t i = 0; i < out; i++) {
                    opal_string_release(lines[i]);
                }
                opal_string_array_free(lines);
                r.error = "AllocationFailureError";
                return r;
            }
            memcpy(segment, value + start, segment_len);
            segment[segment_len] = '\0';
            lines[out++] = segment;
            index++;
            if (value[index - 1] == '\r' && index < length && value[index] == '\n') {
                index++;
            }
            start = index;
            continue;
        }
        index++;
    }
    if (start < length) {
        size_t segment_len = length - start;
        char* segment = (char*)opal_string_alloc(segment_len + 1u);
        if (!segment) {
            for (size_t i = 0; i < out; i++) {
                opal_string_release(lines[i]);
            }
            opal_string_array_free(lines);
            r.error = "AllocationFailureError";
            return r;
        }
        memcpy(segment, value + start, segment_len);
        segment[segment_len] = '\0';
        lines[out++] = segment;
    }

    r.value = lines;
    r.count = (int64_t)out;
    return r;
}

/* Generated callers need an owning array. Keep the raw C ABI intact, and
 * include the final allocation in the fallible operation's transaction. */
OpalSplitResult opal_string_split_lines_managed(const char *text) {
    FsStringArrayResult raw = string_split_lines(text);
    if (raw.error) return (OpalSplitResult){NULL, raw.error};
    const size_t count = (size_t)raw.count;
    void *array = opal_array_alloc(sizeof(char *), _Alignof(char *), count, count, drop_split_lines);
    if (!array) {
        for (size_t i = 0; i < count; ++i) opal_string_release(raw.value[i]);
        opal_string_array_free(raw.value);
        return (OpalSplitResult){NULL, "AllocationFailureError"};
    }
    if (count) memcpy(opal_array_data(array, _Alignof(char *)), raw.value, count * sizeof(char *));
    opal_string_array_free(raw.value);
    return (OpalSplitResult){array, NULL};
}

// These helpers always return managed strings, even for unchanged content.
static FsStringResult opal_text_copy(const char *text, size_t bytes) {
    char *copy = opal_string_alloc(bytes + 1);
    if (!copy) return (FsStringResult){NULL, "AllocationFailureError"};
    memcpy(copy, text, bytes);
    copy[bytes] = '\0';
    return (FsStringResult){copy, NULL};
}

static const char *opal_pattern_error(const char *text, const char *pattern) {
    if (!*text) return "StringEmptyInputError";
    return *pattern ? NULL : "StringEmptySearchTextError";
}

FsStringResult opal_std_string_strip_prefix(const char *text, const char *prefix) {
    const char *error = opal_pattern_error(text, prefix);
    if (error) return (FsStringResult){NULL, error};
    if (opal_std_string_starts_with(text, prefix)) text += strlen(prefix);
    return opal_text_copy(text, strlen(text));
}

FsStringResult opal_std_string_strip_suffix(const char *text, const char *suffix) {
    const char *error = opal_pattern_error(text, suffix);
    if (error) return (FsStringResult){NULL, error};
    size_t bytes = strlen(text);
    if (opal_std_string_ends_with(text, suffix)) bytes -= strlen(suffix);
    return opal_text_copy(text, bytes);
}

static FsStringResult opal_ascii_case(const char *text, int uppercase) {
    FsStringResult output = opal_text_copy(text, strlen(text));
    if (output.error) return output;
    for (char *p = output.value; *p; ++p) {
        if ((unsigned char)*p >= 128) continue;
        if (!uppercase) *p = (char)opal_ascii_lower(*p);
        else if (*p >= 'a' && *p <= 'z') *p -= 'a' - 'A';
    }
    return output;
}

FsStringResult opal_std_string_to_ascii_lowercase(const char *text) {
    return opal_ascii_case(text, 0);
}

FsStringResult opal_std_string_to_ascii_uppercase(const char *text) {
    return opal_ascii_case(text, 1);
}

/* RFC 3986 unreserved octets only: delimiters and existing percent signs
 * belong to the supplied component, never to the surrounding URI syntax. */
static int opal_uri_unreserved(unsigned char c) {
    return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
        (c >= '0' && c <= '9') || c == '-' || c == '.' || c == '_' || c == '~';
}

/* The synchronous entry has no executor dependency. Scheduled calls borrow
 * their source until both passes finish and publish only a complete buffer. */
void opal_std_uri_encode_component_chunked(FsStringResult *result, const char *text,
                                           int32_t (*poll)(void)) {
    *result = (FsStringResult){NULL, NULL};
    static const char hex[] = "0123456789ABCDEF";
    const unsigned char *input = (const unsigned char *)text;
    size_t size = 1;
    for (size_t i = 0; input[i]; ++i) {
        if (poll && i % OPAL_SCALAR_SCAN_BYTES == 0 && poll()) return;
        size_t count = opal_uri_unreserved(input[i]) ? 1 : 3;
        if (size > SIZE_MAX - count) {
            result->error = "AllocationFailureError";
            return;
        }
        size += count;
    }
    char *value = opal_string_allocate(size, 0);
    if (!value) {
        result->error = "AllocationFailureError";
        return;
    }
    char *out = value;
    for (size_t i = 0; input[i]; ++i) {
        if (poll && i % OPAL_SCALAR_SCAN_BYTES == 0 && poll()) {
            opal_string_release(value);
            return;
        }
        unsigned char byte = input[i];
        if (opal_uri_unreserved(byte)) *out++ = (char)byte;
        else {
            *out++ = '%';
            *out++ = hex[byte >> 4];
            *out++ = hex[byte & 15];
        }
    }
    *out = '\0';
    result->value = value;
}

FsStringResult opal_std_uri_encode_component(const char *text) {
    FsStringResult result;
    opal_std_uri_encode_component_chunked(&result, text, NULL);
    return result;
}

// Advance over one run of whitespace or non-whitespace. Treat malformed bytes
// defensively as text and always make progress, as in the existing trim API.
static const char *opal_skip_run(const char *text, int whitespace) {
    while (*text) {
        uint32_t scalar;
        size_t bytes;
        int valid = opal_utf8_decode_scalar((const unsigned char *)text, &scalar, &bytes);
        if ((valid && opal_is_unicode_white_space(scalar)) != whitespace) break;
        text += valid ? bytes : 1;
    }
    return text;
}

FsStringResult opal_std_string_trim_leading_whitespace(const char *text) {
    const char *start = opal_skip_run(text, 1);
    return opal_text_copy(start, strlen(start));
}

FsStringResult opal_std_string_trim_trailing_whitespace(const char *text) {
    const char *end = text;
    const char *start = opal_skip_run(text, 1);
    while (*start) {
        end = opal_skip_run(start, 0);
        start = opal_skip_run(end, 1);
    }
    return opal_text_copy(text, (size_t)(end - text));
}

// NULL separator means whitespace mode. NULL cursor means no fields remain;
// an empty cursor after a literal separator still denotes a final empty field.
static const char *opal_next_field(const char **cursor, const char *separator, size_t step, size_t *size) {
    const char *start = *cursor;
    if (!start) return NULL;
    const char *end;
    if (separator) {
        end = strstr(start, separator);
        *cursor = end ? end + step : NULL;
        if (!end) end = start + strlen(start);
    } else {
        start = opal_skip_run(start, 1);
        if (!*start) return NULL;
        end = opal_skip_run(start, 0);
        *cursor = end;
    }
    *size = (size_t)(end - start);
    return start;
}

static OpalSplitResult opal_split_fields(const char *text, const char *separator) {
    if (!*text) return (OpalSplitResult){NULL, "StringEmptyInputError"};
    if (separator && !*separator) return (OpalSplitResult){NULL, "StringEmptySearchTextError"};
    const size_t step = separator ? strlen(separator) : 0;
    const char *cursor = text;
    size_t count = 0, size;
    while (opal_next_field(&cursor, separator, step, &size)) ++count;
    // Allocate the final array first. Publish its length only on success.
    void *array = opal_array_alloc(sizeof(char *), _Alignof(char *), 0, count, drop_split_lines);
    if (!array) return (OpalSplitResult){NULL, "AllocationFailureError"};
    char **fields = opal_array_data(array, _Alignof(char *));
    cursor = text;
    for (size_t i = 0; i < count; ++i) {
        const char *start = opal_next_field(&cursor, separator, step, &size);
        FsStringResult field = opal_text_copy(start, size);
        if (field.error) {
            // Release one leaf at a time: rollback must not allocate a spill stack.
            for (size_t j = 0; j < i; ++j) opal_string_release(fields[j]);
            opal_rc_dec(array);
            return (OpalSplitResult){NULL, field.error};
        }
        fields[i] = field.value;
    }
    opal_array_set_len(array, count);
    return (OpalSplitResult){array, NULL};
}

OpalSplitResult opal_std_string_split(const char *text, const char *separator) {
    return opal_split_fields(text, separator);
}

OpalSplitResult opal_std_string_split_whitespace(const char *text) {
    return opal_split_fields(text, NULL);
}

FsStringResult opal_std_string_replace_all(const char *text, const char *needle, const char *replacement) {
    const char *error = opal_pattern_error(text, needle);
    if (error) return (FsStringResult){NULL, error};
    const size_t matches = (size_t)opal_std_string_count(text, needle);
    const size_t step = strlen(needle), width = strlen(replacement);
    // Matches are disjoint, so their total size cannot exceed strlen(text).
    const size_t kept = strlen(text) - matches * step;
    if (matches && width > (SIZE_MAX - kept - 1) / matches)
        return (FsStringResult){NULL, "AllocationFailureError"};
    char *output = opal_string_alloc(kept + matches * width + 1);
    if (!output) return (FsStringResult){NULL, "AllocationFailureError"};
    char *dest = output;
    const char *match;
    while ((match = strstr(text, needle)) != NULL) {
        size_t bytes = (size_t)(match - text);
        memcpy(dest, text, bytes);
        dest += bytes;
        memcpy(dest, replacement, width);
        dest += width;
        text = match + step;
    }
    memcpy(dest, text, strlen(text) + 1);
    return (FsStringResult){output, NULL};
}

static FsStringResult opal_repeat_text(const char *text, int64_t count, int32_t (*poll)(void)) {
    if (!*text) return (FsStringResult){NULL, "StringEmptyInputError"};
    if (count < 0) return (FsStringResult){NULL, "StringNegativeCountError"};
    size_t width = 0;
    if (!poll) width = strlen(text);
    else while (text[width]) {
        if (width % OPAL_SCALAR_SCAN_BYTES == 0 && poll()) return (FsStringResult){NULL, NULL};
        ++width;
    }
    if ((uint64_t)count > (SIZE_MAX - 1) / width)
        return (FsStringResult){NULL, "AllocationFailureError"};
    size_t bytes = (size_t)count * width;
    char *output = opal_std_string_alloc_private(bytes + 1);
    if (!output) return (FsStringResult){NULL, "AllocationFailureError"};
    // Carry the budget across repetitions: neither a long source nor many
    // short copies can bypass a checkpoint. The prefix is never published.
    size_t offset = 0, remaining = 0;
    for (size_t i = 0; i < bytes;) {
        if (!remaining) {
            if (poll && poll()) {
                opal_string_release(output);
                return (FsStringResult){NULL, NULL};
            }
            remaining = poll ? OPAL_SCALAR_SCAN_BYTES : width;
        }
        size_t take = width - offset;
        if (take > remaining) take = remaining;
        memcpy(output + i, text + offset, take);
        i += take;
        remaining -= take;
        offset += take;
        if (offset == width) offset = 0;
    }
    output[bytes] = '\0';
    return (FsStringResult){output, NULL};
}

FsStringResult opal_std_string_repeat(const char *text, int64_t count) {
    return opal_repeat_text(text, count, NULL);
}

void opal_std_string_repeat_chunked(FsStringResult *out, const char *text,
                                    int64_t count, int32_t (*poll)(void)) {
    *out = opal_repeat_text(text, count, poll);
}

_Bool opal_std_string_is_blank_chunked(const char* value, int32_t (*poll)(void)) {
    if (!value) { fprintf(stderr, "Runtime error: string_is_blank called with NULL string pointer\n"); exit(1); }
    size_t remaining = 0;
    const unsigned char* cursor = (const unsigned char*)value;
    while (*cursor != '\0') {
        uint32_t codepoint = 0u;
        size_t scalar_len = 0u;
        /* Reserve a whole scalar before decoding even malformed input. */
        if (remaining < 4) {
            if (poll && poll()) return 0;
            remaining = OPAL_SCALAR_SCAN_BYTES;
        }
        if (!opal_utf8_decode_scalar(cursor, &codepoint, &scalar_len)) {
            return 0;
        }
        if (!opal_is_unicode_white_space(codepoint)) {
            return 0;
        }
        remaining -= scalar_len;
        cursor += scalar_len;
    }
    return 1;
}

int8_t string_is_blank(const char* value) {
    return opal_std_string_is_blank_chunked(value, NULL);
}

FsStringResult string_trim_whitespace(const char* value) {
    FsStringResult r;
    r.value = NULL;
    r.error = NULL;

    if (!value) { fprintf(stderr, "Runtime error: string_trim_whitespace called with NULL string pointer\n"); exit(1); }
    if (value[0] == '\0') {
        r.value = opal_string_duplicate("");
        if (!r.value) {
            r.error = "AllocationFailureError";
        }
        return r;
    }

    const unsigned char* cursor = (const unsigned char*)value;
    const char* start = NULL;
    const char* end = NULL;
    while (*cursor != '\0') {
        uint32_t codepoint = 0u;
        size_t scalar_len = 0u;
        if (!opal_utf8_decode_scalar(cursor, &codepoint, &scalar_len)) {
            r.value = opal_string_duplicate((const char*)cursor);
            if (!r.value) {
                r.error = "AllocationFailureError";
            }
            return r;
        }
        if (!opal_is_unicode_white_space(codepoint)) {
            if (!start) {
                start = (const char*)cursor;
            }
            end = (const char*)cursor + scalar_len;
        }
        cursor += scalar_len;
    }

    if (!start) {
        r.value = opal_string_duplicate("");
        if (!r.value) {
            r.error = "AllocationFailureError";
        }
        return r;
    }

    return opal_text_copy(start, (size_t)(end - start));
}

FsStringResult string_take_prefix(const char* value, int64_t count) {
    FsStringResult r;
    r.value = NULL;
    r.error = NULL;
    if (!value) { fprintf(stderr, "Runtime error: string_take_prefix called with NULL string pointer\n"); exit(1); }
    if (count < 0) {
        r.error = "StringNegativeCountError";
        return r;
    }
    int64_t length = string_length(value);
    if (count > length) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    if (count == 0) {
        r.value = opal_string_duplicate("");
        if (!r.value) {
            r.error = "AllocationFailureError";
        }
        return r;
    }
    const unsigned char* cursor = (const unsigned char*)value;
    int64_t seen = 0;
    while (*cursor != '\0' && seen < count) {
        uint32_t codepoint = 0u;
        size_t scalar_len = 0u;
        if (!opal_utf8_decode_scalar(cursor, &codepoint, &scalar_len)) {
            break;
        }
        cursor += scalar_len;
        seen++;
    }
    size_t prefix_len = (size_t)((const char*)cursor - value);
    char* result = (char*)opal_string_alloc(prefix_len + 1u);
    if (!result) {
        r.error = "AllocationFailureError";
        return r;
    }
    memcpy(result, value, prefix_len);
    result[prefix_len] = '\0';
    r.value = result;
    return r;
}

FsStringResult string_take_suffix(const char* value, int64_t count) {
    FsStringResult r;
    r.value = NULL;
    r.error = NULL;
    if (!value) { fprintf(stderr, "Runtime error: string_take_suffix called with NULL string pointer\n"); exit(1); }
    if (count < 0) {
        r.error = "StringNegativeCountError";
        return r;
    }
    int64_t length = string_length(value);
    if (count > length) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    if (count == 0) {
        r.value = opal_string_duplicate("");
        if (!r.value) {
            r.error = "AllocationFailureError";
        }
        return r;
    }
    int64_t start_index = length - count;
    const unsigned char* cursor = (const unsigned char*)value;
    const char* start = value;
    int64_t seen = 0;
    while (*cursor != '\0') {
        if (opal_utf8_is_scalar_start(*cursor)) {
            if (seen == start_index) {
                start = (const char*)cursor;
                break;
            }
            seen++;
        }
        cursor++;
    }
    r.value = opal_string_duplicate(start);
    if (!r.value) {
        r.error = "AllocationFailureError";
    }
    return r;
}

#include "opal_locality.h"
#include "opal_string_ranges.h"
#include "opal_string_search.h"
#include "opal_string_transform.h"
#include "opal_string_split.h"

static const char* opal_string_scalar_boundary(const char* value, int64_t scalar_index) {
    if (scalar_index == 0) {
        return value;
    }
    const unsigned char* cursor = (const unsigned char*)value;
    int64_t seen = 0;
    while (*cursor != '\0') {
        if (opal_utf8_is_scalar_start(*cursor)) {
            if (seen == scalar_index) {
                return (const char*)cursor;
            }
            seen++;
        }
        cursor++;
    }
    return (const char*)cursor;
}

FsStringResult string_extract_range(const char* value, int64_t start_index, int64_t end_index) {
    FsStringResult r;
    r.value = NULL;
    r.error = NULL;
    if (!value) { fprintf(stderr, "Runtime error: string_extract_range called with NULL string pointer\n"); exit(1); }
    if (start_index < 0 || end_index < 0) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    if (end_index < start_index) {
        r.error = "StringRangeOrderError";
        return r;
    }
    int64_t length = string_length(value);
    if (end_index > length) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    const char* start = opal_string_scalar_boundary(value, start_index);
    const char* end = opal_string_scalar_boundary(value, end_index);
    size_t range_len = (size_t)(end - start);
    char* result = (char*)opal_string_alloc(range_len + 1u);
    if (!result) {
        r.error = "AllocationFailureError";
        return r;
    }
    memcpy(result, start, range_len);
    result[range_len] = '\0';
    r.value = result;
    return r;
}

FsStringResult string_insert_at(const char* value, int64_t scalar_index, const char* inserted) {
    FsStringResult r;
    r.value = NULL;
    r.error = NULL;
    if (!value) { fprintf(stderr, "Runtime error: string_insert_at called with NULL string pointer\n"); exit(1); }
    if (!inserted) { fprintf(stderr, "Runtime error: string_insert_at called with NULL inserted pointer\n"); exit(1); }
    if (scalar_index < 0) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    int64_t length = string_length(value);
    if (scalar_index > length) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    const char* boundary = opal_string_scalar_boundary(value, scalar_index);
    size_t prefix_len = (size_t)(boundary - value);
    size_t inserted_len = strlen(inserted);
    size_t suffix_len = strlen(boundary);
    if (prefix_len > SIZE_MAX - inserted_len || prefix_len + inserted_len > SIZE_MAX - suffix_len - 1u) {
        r.error = "AllocationFailureError";
        return r;
    }
    size_t total_len = prefix_len + inserted_len + suffix_len;
    char* result = (char*)opal_string_alloc(total_len + 1u);
    if (!result) {
        r.error = "AllocationFailureError";
        return r;
    }
    memcpy(result, value, prefix_len);
    memcpy(result + prefix_len, inserted, inserted_len);
    memcpy(result + prefix_len + inserted_len, boundary, suffix_len);
    result[total_len] = '\0';
    r.value = result;
    return r;
}

FsStringResult string_delete_range(const char* value, int64_t start_index, int64_t end_index) {
    FsStringResult r;
    r.value = NULL;
    r.error = NULL;
    if (!value) { fprintf(stderr, "Runtime error: string_delete_range called with NULL string pointer\n"); exit(1); }
    if (start_index < 0 || end_index < 0) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    if (end_index < start_index) {
        r.error = "StringRangeOrderError";
        return r;
    }
    int64_t length = string_length(value);
    if (end_index > length) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    const char* start = opal_string_scalar_boundary(value, start_index);
    const char* end = opal_string_scalar_boundary(value, end_index);
    size_t prefix_len = (size_t)(start - value);
    size_t suffix_len = strlen(end);
    if (prefix_len > SIZE_MAX - suffix_len - 1u) {
        r.error = "AllocationFailureError";
        return r;
    }
    size_t total_len = prefix_len + suffix_len;
    char* result = (char*)opal_string_alloc(total_len + 1u);
    if (!result) {
        r.error = "AllocationFailureError";
        return r;
    }
    memcpy(result, value, prefix_len);
    memcpy(result + prefix_len, end, suffix_len);
    result[total_len] = '\0';
    r.value = result;
    return r;
}

FsStringResult string_replace_range(const char* value, int64_t start_index, int64_t end_index, const char* replacement) {
    FsStringResult r;
    r.value = NULL;
    r.error = NULL;
    if (!value) { fprintf(stderr, "Runtime error: string_replace_range called with NULL string pointer\n"); exit(1); }
    if (!replacement) { fprintf(stderr, "Runtime error: string_replace_range called with NULL replacement pointer\n"); exit(1); }
    if (start_index < 0 || end_index < 0) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    if (end_index < start_index) {
        r.error = "StringRangeOrderError";
        return r;
    }
    int64_t length = string_length(value);
    if (end_index > length) {
        r.error = "StringRangeOutOfBoundsError";
        return r;
    }
    const char* start = opal_string_scalar_boundary(value, start_index);
    const char* end = opal_string_scalar_boundary(value, end_index);
    size_t prefix_len = (size_t)(start - value);
    size_t replacement_len = strlen(replacement);
    size_t suffix_len = strlen(end);
    if (prefix_len > SIZE_MAX - replacement_len || prefix_len + replacement_len > SIZE_MAX - suffix_len - 1u) {
        r.error = "AllocationFailureError";
        return r;
    }
    size_t total_len = prefix_len + replacement_len + suffix_len;
    char* result = (char*)opal_string_alloc(total_len + 1u);
    if (!result) {
        r.error = "AllocationFailureError";
        return r;
    }
    memcpy(result, value, prefix_len);
    memcpy(result + prefix_len, replacement, replacement_len);
    memcpy(result + prefix_len + replacement_len, end, suffix_len);
    result[total_len] = '\0';
    r.value = result;
    return r;
}

static int opal_terminal_layout_is_extend(uint32_t codepoint) {
    return (codepoint >= 0x0300u && codepoint <= 0x036Fu)
        || (codepoint >= 0x0483u && codepoint <= 0x0489u)
        || (codepoint >= 0x0591u && codepoint <= 0x05BDu)
        || codepoint == 0x05BFu
        || (codepoint >= 0x05C1u && codepoint <= 0x05C2u)
        || (codepoint >= 0x05C4u && codepoint <= 0x05C5u)
        || codepoint == 0x05C7u
        || (codepoint >= 0x0610u && codepoint <= 0x061Au)
        || (codepoint >= 0x064Bu && codepoint <= 0x065Fu)
        || codepoint == 0x0670u
        || (codepoint >= 0x06D6u && codepoint <= 0x06DCu)
        || (codepoint >= 0x06DFu && codepoint <= 0x06E4u)
        || (codepoint >= 0x06E7u && codepoint <= 0x06E8u)
        || (codepoint >= 0x06EAu && codepoint <= 0x06EDu)
        || (codepoint >= 0x0711u && codepoint <= 0x074Au)
        || (codepoint >= 0x07A6u && codepoint <= 0x07B0u)
        || (codepoint >= 0x07EBu && codepoint <= 0x07F3u)
        || (codepoint >= 0x0816u && codepoint <= 0x082Du)
        || (codepoint >= 0x0859u && codepoint <= 0x085Bu)
        || (codepoint >= 0x08D3u && codepoint <= 0x0903u)
        || codepoint == 0x093Au
        || codepoint == 0x093Cu
        || (codepoint >= 0x0941u && codepoint <= 0x0948u)
        || codepoint == 0x094Du
        || (codepoint >= 0x0951u && codepoint <= 0x0957u)
        || (codepoint >= 0x0962u && codepoint <= 0x0963u)
        || codepoint == 0x0981u
        || codepoint == 0x09BCu
        || (codepoint >= 0x09C1u && codepoint <= 0x09C4u)
        || codepoint == 0x09CDu
        || (codepoint >= 0x09E2u && codepoint <= 0x09E3u)
        || (codepoint >= 0x0A01u && codepoint <= 0x0A02u)
        || codepoint == 0x0A3Cu
        || (codepoint >= 0x0A41u && codepoint <= 0x0A4Du)
        || codepoint == 0x0A51u
        || (codepoint >= 0x0A70u && codepoint <= 0x0A75u)
        || (codepoint >= 0x0A81u && codepoint <= 0x0A82u)
        || codepoint == 0x0ABCu
        || (codepoint >= 0x0AC1u && codepoint <= 0x0ACDu)
        || (codepoint >= 0x0AE2u && codepoint <= 0x0AE3u)
        || codepoint == 0x0B01u
        || codepoint == 0x0B3Cu
        || codepoint == 0x0B3Fu
        || (codepoint >= 0x0B41u && codepoint <= 0x0B44u)
        || codepoint == 0x0B4Du
        || codepoint == 0x0B56u
        || (codepoint >= 0x0B62u && codepoint <= 0x0B63u)
        || codepoint == 0x0B82u
        || codepoint == 0x0BC0u
        || codepoint == 0x0BCDu
        || codepoint == 0x0C00u
        || codepoint == 0x0C04u
        || (codepoint >= 0x0C3Eu && codepoint <= 0x0C4Du)
        || (codepoint >= 0x0C55u && codepoint <= 0x0C56u)
        || (codepoint >= 0x0C62u && codepoint <= 0x0C63u)
        || codepoint == 0x0C81u
        || codepoint == 0x0CBCu
        || codepoint == 0x0CBFu
        || codepoint == 0x0CC6u
        || (codepoint >= 0x0CCCu && codepoint <= 0x0CCDu)
        || (codepoint >= 0x0CE2u && codepoint <= 0x0CE3u)
        || (codepoint >= 0x0D00u && codepoint <= 0x0D01u)
        || (codepoint >= 0x0D3Bu && codepoint <= 0x0D3Cu)
        || (codepoint >= 0x0D41u && codepoint <= 0x0D44u)
        || codepoint == 0x0D4Du
        || (codepoint >= 0x0D62u && codepoint <= 0x0D63u)
        || codepoint == 0x0DCAu
        || (codepoint >= 0x0DD2u && codepoint <= 0x0DD6u)
        || codepoint == 0x0E31u
        || (codepoint >= 0x0E34u && codepoint <= 0x0E3Au)
        || (codepoint >= 0x0E47u && codepoint <= 0x0E4Eu)
        || codepoint == 0x0EB1u
        || (codepoint >= 0x0EB4u && codepoint <= 0x0EBCu)
        || (codepoint >= 0x0EC8u && codepoint <= 0x0ECDu)
        || (codepoint >= 0x0F18u && codepoint <= 0x0F19u)
        || codepoint == 0x0F35u
        || codepoint == 0x0F37u
        || codepoint == 0x0F39u
        || (codepoint >= 0x0F71u && codepoint <= 0x0F84u)
        || (codepoint >= 0x0F86u && codepoint <= 0x0F87u)
        || (codepoint >= 0x0F8Du && codepoint <= 0x0FBCu)
        || codepoint == 0x0FC6u
        || (codepoint >= 0x1AB0u && codepoint <= 0x1AFFu)
        || (codepoint >= 0x1DC0u && codepoint <= 0x1DFFu)
        || (codepoint >= 0x20D0u && codepoint <= 0x20FFu)
        || (codepoint >= 0xFE00u && codepoint <= 0xFE0Fu)
        || (codepoint >= 0xE0100u && codepoint <= 0xE01EFu)
        || (codepoint >= 0x1F3FBu && codepoint <= 0x1F3FFu);
}

static int opal_terminal_layout_is_regional_indicator(uint32_t codepoint) {
    return codepoint >= 0x1F1E6u && codepoint <= 0x1F1FFu;
}

static int opal_terminal_layout_is_wide(uint32_t codepoint) {
    return (codepoint >= 0x1100u && codepoint <= 0x115Fu)
        || (codepoint >= 0x231Au && codepoint <= 0x231Bu)
        || (codepoint >= 0x2329u && codepoint <= 0x232Au)
        || (codepoint >= 0x23E9u && codepoint <= 0x23ECu)
        || codepoint == 0x23F0u
        || codepoint == 0x23F3u
        || (codepoint >= 0x25FDu && codepoint <= 0x25FEu)
        || (codepoint >= 0x2614u && codepoint <= 0x2615u)
        || (codepoint >= 0x2648u && codepoint <= 0x2653u)
        || codepoint == 0x267Fu
        || codepoint == 0x2693u
        || codepoint == 0x26A1u
        || (codepoint >= 0x26AAu && codepoint <= 0x26ABu)
        || (codepoint >= 0x26BDu && codepoint <= 0x26BEu)
        || (codepoint >= 0x26C4u && codepoint <= 0x26C5u)
        || codepoint == 0x26CEu
        || codepoint == 0x26D4u
        || codepoint == 0x26EAu
        || (codepoint >= 0x26F2u && codepoint <= 0x26F3u)
        || codepoint == 0x26F5u
        || codepoint == 0x26FAu
        || codepoint == 0x26FDu
        || codepoint == 0x2705u
        || (codepoint >= 0x270Au && codepoint <= 0x270Bu)
        || codepoint == 0x2728u
        || codepoint == 0x274Cu
        || codepoint == 0x274Eu
        || (codepoint >= 0x2753u && codepoint <= 0x2755u)
        || codepoint == 0x2757u
        || (codepoint >= 0x2795u && codepoint <= 0x2797u)
        || codepoint == 0x27B0u
        || codepoint == 0x27BFu
        || (codepoint >= 0x2B1Bu && codepoint <= 0x2B1Cu)
        || codepoint == 0x2B50u
        || codepoint == 0x2B55u
        || (codepoint >= 0x2E80u && codepoint <= 0xA4CFu)
        || (codepoint >= 0xAC00u && codepoint <= 0xD7A3u)
        || (codepoint >= 0xF900u && codepoint <= 0xFAFFu)
        || (codepoint >= 0xFE10u && codepoint <= 0xFE19u)
        || (codepoint >= 0xFE30u && codepoint <= 0xFE6Fu)
        || (codepoint >= 0xFF00u && codepoint <= 0xFF60u)
        || (codepoint >= 0xFFE0u && codepoint <= 0xFFE6u)
        || (codepoint >= 0x1F000u && codepoint <= 0x1FAFFu)
        || (codepoint >= 0x20000u && codepoint <= 0x3FFFDu);
}

static int opal_terminal_layout_is_emoji(uint32_t codepoint) {
    return (codepoint >= 0x2600u && codepoint <= 0x27BFu)
        || (codepoint >= 0x1F000u && codepoint <= 0x1FAFFu);
}

static const unsigned char* opal_terminal_layout_next_scalar_end(const unsigned char* cursor) {
    if (!cursor || *cursor == '\0') {
        return cursor;
    }
    cursor++;
    while (*cursor != '\0' && !opal_utf8_is_scalar_start(*cursor)) {
        cursor++;
    }
    return cursor;
}

static const unsigned char* opal_terminal_layout_next_grapheme_end(const unsigned char* start) {
    const unsigned char* cursor = opal_terminal_layout_next_scalar_end(start);
    uint32_t first_codepoint = 0u;
    size_t first_len = 0u;
    int join_next = 0;
    if (opal_utf8_decode_scalar(start, &first_codepoint, &first_len)
        && opal_terminal_layout_is_regional_indicator(first_codepoint)
        && *cursor != '\0') {
        uint32_t second_codepoint = 0u;
        size_t second_len = 0u;
        if (opal_utf8_decode_scalar(cursor, &second_codepoint, &second_len)
            && opal_terminal_layout_is_regional_indicator(second_codepoint)) {
            return cursor + second_len;
        }
    }
    while (*cursor != '\0') {
        uint32_t codepoint = 0u;
        size_t scalar_len = 0u;
        if (!opal_utf8_decode_scalar(cursor, &codepoint, &scalar_len)) {
            return opal_terminal_layout_next_scalar_end(cursor);
        }
        if (opal_terminal_layout_is_extend(codepoint)) {
            cursor += scalar_len;
            continue;
        }
        if (codepoint == 0x200Du) {
            cursor += scalar_len;
            join_next = 1;
            continue;
        }
        if (join_next) {
            cursor += scalar_len;
            join_next = 0;
            continue;
        }
        break;
    }
    return cursor;
}

static int64_t opal_terminal_layout_grapheme_width(const unsigned char* start, const unsigned char* end) {
    int has_joiner = 0;
    int has_emoji = 0;
    int64_t width = 0;
    const unsigned char* cursor = start;
    while (cursor < end && *cursor != '\0') {
        uint32_t codepoint = 0u;
        size_t scalar_len = 0u;
        if (!opal_utf8_decode_scalar(cursor, &codepoint, &scalar_len)) {
            break;
        }
        if (codepoint == 0x200Du) {
            has_joiner = 1;
        }
        if (opal_terminal_layout_is_emoji(codepoint)) {
            has_emoji = 1;
        }
        if (codepoint == 0x200Du || opal_terminal_layout_is_extend(codepoint) || codepoint < 0x20u || (codepoint >= 0x7Fu && codepoint < 0xA0u)) {
            width += 0;
        } else if (opal_terminal_layout_is_regional_indicator(codepoint)) {
            width += 1;
        } else if (opal_terminal_layout_is_wide(codepoint)) {
            width += 2;
        } else {
            width += 1;
        }
        cursor += scalar_len;
    }
    int regional_count = 0;
    int has_keycap = 0;
    cursor = start;
    while (cursor < end && *cursor != '\0') {
        uint32_t codepoint = 0u;
        size_t scalar_len = 0u;
        if (!opal_utf8_decode_scalar(cursor, &codepoint, &scalar_len)) {
            break;
        }
        if (opal_terminal_layout_is_regional_indicator(codepoint)) {
            regional_count++;
        }
        if (codepoint == 0x20E3u) {
            has_keycap = 1;
        }
        cursor += scalar_len;
    }
    if ((has_joiner && has_emoji) || regional_count >= 2 || has_keycap) {
        return 2;
    }
    return width;
}

int64_t terminal_text_cell_width(const char* value) {
    if (!value) { fprintf(stderr, "Runtime error: terminal_text_cell_width called with NULL string pointer\n"); exit(1); }
    int64_t width = 0;
    const unsigned char* cursor = (const unsigned char*)value;
    while (*cursor != '\0') {
        const unsigned char* next = opal_terminal_layout_next_grapheme_end(cursor);
        width += opal_terminal_layout_grapheme_width(cursor, next);
        cursor = next;
    }
    return width;
}

FsStringInt64Result terminal_text_clip_to_cells(const char* value, int64_t max_cells) {
    FsStringInt64Result r;
    r.value = NULL;
    r.used_cells = 0;
    r.error = NULL;
    if (!value) { fprintf(stderr, "Runtime error: terminal_text_clip_to_cells called with NULL string pointer\n"); exit(1); }
    if (max_cells < 0) {
        r.error = "NegativeCellLimit";
        return r;
    }

    const unsigned char* start = (const unsigned char*)value;
    const unsigned char* cursor = start;
    const unsigned char* end = start;
    int64_t used_cells = 0;
    while (*cursor != '\0') {
        const unsigned char* next = opal_terminal_layout_next_grapheme_end(cursor);
        int64_t width = opal_terminal_layout_grapheme_width(cursor, next);
        if (width > max_cells - used_cells) {
            break;
        }
        used_cells += width;
        end = next;
        cursor = next;
    }

    size_t byte_len = (size_t)(end - start);
    char* result = (char*)opal_string_alloc(byte_len + 1u);
    if (!result) {
        r.error = "AllocationFailureError";
        return r;
    }
    memcpy(result, value, byte_len);
    result[byte_len] = '\0';
    r.value = result;
    r.used_cells = used_cells;
    return r;
}

StringBuilderStringResult string_join(const char** values, int64_t count, const char* separator) {
    StringBuilderStringResult result;
    result.value = NULL;
    result.error = NULL;
    if (!values && count != 0) { fprintf(stderr, "Runtime error: string_join called with NULL array pointer and non-zero length\n"); exit(1); }
    if (count < 0) { fprintf(stderr, "Runtime error: string_join called with negative length\n"); exit(1); }

    const char* safe_separator = separator ? separator : "";
    size_t separator_length = strlen(safe_separator);
    size_t total_length = 0;

    for (int64_t index = 0; index < count; index++) {
        const char* value = values[index] ? values[index] : "";
        size_t value_length = strlen(value);
        if (SIZE_MAX - total_length < value_length) {
            fprintf(stderr, "Runtime error: string_join size overflow\n");
            exit(1);
        }
        total_length += value_length;
        if (index + 1 < count) {
            if (SIZE_MAX - total_length < separator_length) {
                fprintf(stderr, "Runtime error: string_join separator overflow\n");
                exit(1);
            }
            total_length += separator_length;
        }
    }

    char* joined = (char*)opal_string_alloc(total_length + 1u);
    if (!joined) {
        result.error = "AllocationFailureError";
        return result;
    }
    size_t offset = 0;
    for (int64_t index = 0; index < count; index++) {
        const char* value = values[index] ? values[index] : "";
        size_t value_length = strlen(value);
        memcpy(joined + offset, value, value_length);
        offset += value_length;
        if (index + 1 < count) {
            memcpy(joined + offset, safe_separator, separator_length);
            offset += separator_length;
        }
    }
    joined[offset] = '\0';
    result.value = joined;
    return result;
}

OpalStringBuilder* string_builder_new(void) {
    OpalStringBuilder* builder = opal_rc_alloc_tracked(sizeof(*builder), opal_drop_builder,
                                                      OPAL_RC_DEBUG_COUNTER_BUILDERS);
    if (!builder) { fprintf(stderr, "Runtime error: out of memory\n"); exit(1); }
    builder->buffer = opal_string_duplicate_or_die("");
    builder->capacity = 1u;
    builder->length = 0u;
    builder->finished = 0;
    return builder;
}

StringBuilderVoidResult string_builder_push(OpalStringBuilder* builder, const char* value) {
    if (!builder || builder->finished) {
        return (StringBuilderVoidResult){ NULL, "BuilderFinishedError" };
    }

    const char* safe_value = value ? value : "";
    size_t value_length = strlen(safe_value);
    if (builder->length == SIZE_MAX ||
        value_length > SIZE_MAX - builder->length - 1u) {
        return (StringBuilderVoidResult){ NULL, "AllocationFailureError" };
    }

    const char* capacity_error = string_builder_ensure_capacity(builder, builder->length + value_length + 1u);
    if (capacity_error) {
        return (StringBuilderVoidResult){ NULL, capacity_error };
    }

    memcpy(builder->buffer + builder->length, safe_value, value_length);
    builder->length += value_length;
    builder->buffer[builder->length] = '\0';
    return (StringBuilderVoidResult){ NULL, NULL };
}

StringBuilderStringResult string_builder_finish(OpalStringBuilder* builder) {
    if (!builder || builder->finished) {
        return (StringBuilderStringResult){ NULL, "BuilderFinishedError" };
    }

    char* result = opal_string_duplicate(builder->buffer ? builder->buffer : "");
    if (!result) return (StringBuilderStringResult){ NULL, "AllocationFailureError" };
    builder->finished = 1;
    if (builder->buffer) {
        opal_string_release(builder->buffer);
        builder->buffer = NULL;
    }
    builder->length = 0u;
    builder->capacity = 0u;
    return (StringBuilderStringResult){ result, NULL };
}

int64_t array_length(const void* array, int64_t length) {
    if (!array && length != 0) { fprintf(stderr, "Runtime error: array_length called with NULL array pointer and non-zero length\n"); exit(1); }
    if (length < 0) { fprintf(stderr, "Runtime error: array_length called with negative length\n"); exit(1); }
    return length;
}

static void opal_write_repeated(FILE* stream, char value, size_t count) {
    for (size_t index = 0; index < count; index++) {
        fputc((int)value, stream);
    }
}

static size_t opal_utf8_scalar_count(const char* text, size_t length) {
    size_t count = 0u;
    for (size_t index = 0; index < length; index++) {
        if ((((unsigned char)text[index]) & 0xC0u) != 0x80u) {
            count++;
        }
    }
    return count;
}

static int opal_runtime_has_string_index_source_context(void) {
    return opal_runtime_string_index_source_path != NULL
        && opal_runtime_string_index_source_text != NULL
        && opal_runtime_string_index_source_text[0] != '\0'
        && opal_runtime_string_index_span_len > 0u;
}

static void opal_render_string_index_bounds_error(uint64_t index, uint64_t length) {
    const char* source_path = opal_runtime_string_index_source_path;
    const char* source_text = opal_runtime_string_index_source_text;
    size_t source_length = strlen(source_text);
    size_t span_start = (size_t)opal_runtime_string_index_span_start;
    size_t span_length = (size_t)opal_runtime_string_index_span_len;
    if (span_start > source_length) {
        span_start = source_length;
    }
    if (span_length > source_length - span_start) {
        span_length = source_length - span_start;
    }
    if (span_length == 0u) {
        span_length = 1u;
    }

    size_t line_number = 1u;
    size_t line_start = 0u;
    for (size_t offset = 0; offset < span_start; offset++) {
        if (source_text[offset] == '\n') {
            line_number++;
            line_start = offset + 1u;
        }
    }

    size_t line_end = line_start;
    while (line_end < source_length && source_text[line_end] != '\n') {
        line_end++;
    }

    size_t column_number = opal_utf8_scalar_count(source_text + line_start, span_start - line_start) + 1u;
    size_t highlight_length = span_length;
    if (span_start + highlight_length > line_end) {
        highlight_length = line_end > span_start ? line_end - span_start : 1u;
    }
    highlight_length = opal_utf8_scalar_count(source_text + span_start, highlight_length);
    if (highlight_length == 0u) {
        highlight_length = 1u;
    }

    fprintf(
        stderr,
        "error[opalescent::runtime::index_out_of_bounds]: string index %" PRIu64 " is out of bounds for length %" PRIu64 "\n",
        index,
        length
    );
    fprintf(stderr, "  --> %s:%zu:%zu\n", source_path, line_number, column_number);
    fprintf(stderr, "   |\n");
    fprintf(stderr, "%4zu | %.*s\n", line_number, (int)(line_end - line_start), source_text + line_start);
    fprintf(stderr, "   | ");
    opal_write_repeated(stderr, ' ', column_number - 1u);
    opal_write_repeated(stderr, '^', highlight_length);
    fprintf(stderr, " string index is out of bounds for this string\n");
    fprintf(stderr, "   |\n");
    fprintf(stderr, "   = help: Ensure the index is within 0 <= index < string.length\n");
}

void opal_array_bounds_error(uint64_t index, uint64_t length) {
    if (opal_runtime_has_string_index_source_context()) {
        opal_render_string_index_bounds_error(index, length);
        exit(1);
    }
    fprintf(stderr, "index %" PRIu64 " is out of bounds for length %" PRIu64 "\n", index, length);
    exit(1);
}
