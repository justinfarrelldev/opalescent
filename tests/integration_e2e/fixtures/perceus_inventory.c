/* Linux linker interposition: count requested storage (including private RC
 * prefixes, transient C buffers, string table and worklist spills), separately
 * from logical ownership counters. Observer storage is not an application root. */
#include "opal_rc.h"
#include "opal_runtime.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

void *__real_malloc(size_t);
void *__real_calloc(size_t, size_t);
void *__real_realloc(void *, size_t);
void __real_free(void *);
char *__real_strdup(const char *);
char *__real_getcwd(char *, size_t);
char *__real_realpath(const char *, char *);
int __real_main(int, char **);
void __real_print_int64(int64_t);

typedef struct Entry {
    uintptr_t key;
    size_t bytes;
    struct Entry *next;
} Entry;

static Entry *inventory[4096];
static size_t live, peak, blocks;

static Entry **lookup(const void *address) {
    uintptr_t key = ~(uintptr_t)address;
    Entry **slot = &inventory[(key >> 4) % 4096];
    while (*slot && (*slot)->key != key) slot = &(*slot)->next;
    return slot;
}

static void *record(void *address, size_t bytes) {
    if (!address) return NULL;
    Entry **slot = lookup(address);
    assert(!*slot && bytes <= SIZE_MAX - live);
    *slot = __real_malloc(sizeof(Entry));
    assert(*slot);
    **slot = (Entry){~(uintptr_t)address, bytes, NULL};
    blocks++;
    live += bytes;
    if (live > peak) peak = live;
    return address;
}

static void forget(Entry **slot) {
    Entry *entry = *slot;
    assert(entry && blocks && live >= entry->bytes);
    live -= entry->bytes;
    blocks--;
    *slot = entry->next;
    __real_free(entry);
}

void *__wrap_malloc(size_t n) { return record(__real_malloc(n), n); }
void *__wrap_calloc(size_t n, size_t size) { return record(__real_calloc(n, size), n * size); }
char *__wrap_strdup(const char *s) { return record(__real_strdup(s), strlen(s) + 1); }
char *__wrap_getcwd(char *buffer, size_t size) {
    char *result = __real_getcwd(buffer, size);
    return !buffer && result ? record(result, strlen(result) + 1) : result;
}
char *__wrap_realpath(const char *path, char *buffer) {
    char *result = __real_realpath(path, buffer);
    return !buffer && result ? record(result, strlen(result) + 1) : result;
}
void *__wrap_realloc(void *p, size_t n) {
    Entry **slot = p ? lookup(p) : NULL;
    void *resized = __real_realloc(p, n);
    if (slot && (resized || !n)) forget(slot);
    return record(resized, n);
}
void __wrap_free(void *p) {
    if (p) forget(lookup(p));
    __real_free(p);
}

static size_t samples;
void __wrap_print_int64(int64_t value) {
    if (getenv("OPAL_CHECK_BATCHES")) {
        static size_t previous[OPAL_RC_DEBUG_COUNTER_KIND_COUNT + 3];
        size_t snapshot[OPAL_RC_DEBUG_COUNTER_KIND_COUNT + 3] = { live, peak, blocks };
        for (int k = 1; k < OPAL_RC_DEBUG_COUNTER_KIND_COUNT; ++k)
            snapshot[k + 3] = opal_rc_debug_live_count_for_test(k);
        if (samples++) assert(!memcmp(snapshot, previous, sizeof(snapshot)));
        memcpy(previous, snapshot, sizeof(previous));
    }
    __real_print_int64(value);
}

#ifdef CHECK_FS_ERRORS
typedef struct { int64_t value; char *error; } Fallible;
extern Fallible inspect(char *);
extern Fallible missing_read(void), missing_metadata(void), missing_directory(void);
extern void opal_string_release(char *);
static void check_errors(void) {
    Fallible (*calls[])(void) = {missing_read, missing_metadata, missing_directory};
    for (int i = 1; i <= 1000; ++i) {
        for (int j = 0; j < 3; ++j) {
            Fallible result = calls[j]();
            assert(result.error && strstr(result.error, "Error:"));
            char *primary = opal_error_new("ReadError");
            char *derived = opal_error_attach_cause(primary, result.error);
            char *second = opal_error_new("CloseError");
            char *combined = opal_error_attach_cause(derived, second);
            opal_string_release(primary);
            opal_string_release(derived);
            opal_string_release(second);
            opal_string_release(result.error);
            Fallible inspected = inspect(combined);
            assert(!inspected.error && inspected.value == 1);
            FsStringResult cause = error_cause(combined);
            FsStringResult suppressed = error_suppressed_at(combined, 0);
            opal_string_release(combined);
            assert(!cause.error && strstr(cause.value, "Error:"));
            assert(!suppressed.error && !strcmp(suppressed.value, "CloseError"));
            opal_string_release(cause.value);
            opal_string_release(suppressed.value);
        }
        if (i % 250 == 0) __wrap_print_int64(i * 3);
    }
}
#endif

int __wrap_main(int argc, char **argv) {
    int status = __real_main(argc, argv);
#ifdef CHECK_FS_ERRORS
    check_errors();
#endif
    if (getenv("OPAL_CHECK_BATCHES")) assert(samples == 4);
    fprintf(stderr, "inventory: peak=%zu live=%zu blocks=%zu rc=%zu\n", peak, live, blocks,
            opal_runtime_live_heap_bytes());
    assert(peak && !live && !blocks && !opal_runtime_live_heap_bytes());
    for (int k = 1; k < OPAL_RC_DEBUG_COUNTER_KIND_COUNT; ++k) {
        size_t allocations = opal_rc_debug_alloc_count_for_test(k);
        assert(allocations == opal_rc_debug_free_count_for_test(k));
        assert(!opal_rc_debug_live_count_for_test(k));
        if (allocations) fprintf(stderr, "kind=%d allocations=%zu\n", k, allocations);
    }
    return status;
}
