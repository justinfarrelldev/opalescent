/* Interpose only generated calls. Preserve the real allocator and its failure
 * contract; a non-null invalid success payload must never reach adoption. */
#include "opal_rc.h"
#include <assert.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*Drop)(void *, void ***, size_t *, size_t *);
void *__real_opal_rc_alloc(size_t, Drop);
void *__real_opal_rc_alloc_reusing(void *, size_t, Drop);
char *__real_opal_string_alloc(uint64_t);
OpalWeakRef *__real_opal_weak_alloc(void *);

static int inject(const char *mode) {
    const char *requested = getenv("OPAL_FAIL");
    if (!requested || strcmp(mode, requested)) return 0;
    opal_test_fail_next_allocation_for_test();
    return 1;
}
#ifdef CHECK_SPLIT
void *__real_opal_array_alloc(size_t, size_t, size_t, size_t, Drop);
void *__wrap_opal_array_alloc(size_t size, size_t align, size_t len, size_t cap, Drop drop) {
    static int failed;
    if (!failed && inject("split")) failed = 1;
    return __real_opal_array_alloc(size, align, len, cap, drop);
}
#endif
void *__wrap_opal_rc_alloc(size_t n, Drop drop) {
    inject("nominal");
    return __real_opal_rc_alloc(n, drop);
}
void *__wrap_opal_rc_alloc_reusing(void *old, size_t n, Drop drop) {
    if (inject("reuse")) {
        /* Model an unavailable donor; the fallback allocator must be checked. */
        opal_rc_dec(old);
        old = NULL;
    }
    return __real_opal_rc_alloc_reusing(old, n, drop);
}
char *__wrap_opal_string_alloc(uint64_t n) {
    inject("interpolation");
    return __real_opal_string_alloc(n);
}
OpalWeakRef *__wrap_opal_weak_alloc(void *target) {
    inject("weak");
    return __real_opal_weak_alloc(target);
}

#ifdef CHECK_FS_ERRORS
typedef struct { void *payload; const char *error; } Result;
typedef struct { char **payload; int64_t count; const char *error; } Listing;
Result __real_read_contents_sync(const char *);
Result __real_read_metadata_sync(const char *);
Listing __real_list_directory_sync(const char *);
static Result poison(Result result) {
    assert(result.error);
    result.payload = (void *)(uintptr_t)1;
    return result;
}
Result __wrap_read_contents_sync(const char *path) { return poison(__real_read_contents_sync(path)); }
Result __wrap_read_metadata_sync(const char *path) { return poison(__real_read_metadata_sync(path)); }
Listing __wrap_list_directory_sync(const char *path) {
    Listing result = __real_list_directory_sync(path);
    assert(result.error);
    result.payload = (char **)(uintptr_t)1;
    result.count = 7;
    return result;
}
#endif
