// Link separately from generated programs to drive failure paths precisely.
#include "opal_runtime.h"
#include "opal_rc.h"
#include <assert.h>
#include <errno.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <string.h>

// opal_string.c allocates one registry entry per field. The RC payload's
// own allocations are internal to opal_rc.c and are not linker-wrapped.
static size_t fail_field;
void *__real_opal_test_malloc_for_test(size_t size);
void *__wrap_opal_test_malloc_for_test(size_t size) {
    if (fail_field && --fail_field == 0) return NULL;
    return __real_opal_test_malloc_for_test(size);
}

static void balanced(void) {
    assert(opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_ARRAYS) == 0);
    assert(opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS) == 0);
}

void opal_std_string_split_chunked(OpalSplitResult *, const char *, const char *, int32_t (*)(void));
void opal_std_string_split_whitespace_chunked(OpalSplitResult *, const char *, int32_t (*)(void));
void opal_std_string_split_lines_chunked(OpalSplitResult *, const char *, int32_t (*)(void));

static void check_split(void) {
    // Fail the array reservation, then each successive field allocation.
    for (size_t i = 0; i <= 4; ++i) {
        for (int mode = 0; mode < 5; ++mode) {
            OpalSplitResult result;
            if (!i) opal_test_fail_next_allocation_for_test();
            fail_field = i;
            if (!mode) opal_std_string_split_chunked(&result, ",a,b,", ",", NULL);
            else if (mode == 1) opal_std_string_split_lines_chunked(&result, "a\nb\nc\nd", NULL);
            else if (mode == 2) opal_std_string_split_whitespace_chunked(&result, " a  b c d ", NULL);
            else if (mode == 3) result = opal_std_string_split_whitespace(" a  b c d ");
            else result = opal_std_string_split(",a,b,", ",");
            assert(!result.value && result.error && !strcmp(result.error, "AllocationFailureError"));
            assert(!fail_field);
            balanced();
        }
    }
}

#define CHECK_ERROR(call, expected) do { \
    const char *error = (call).error; \
    assert(error && !strcmp(error, expected)); \
} while (0)

// The C ABI keeps buffers opaque; supply the runtime layout for a sparse probe.
struct OpalBytes { size_t length; uint8_t *data; };

int __wrap_stat(const char *path, struct stat *info) {
    (void)info;
    errno = !strcmp(path, "denied") ? EACCES : EIO;
    return -1;
}

static void check_binary_bounds(void) {
    struct OpalBytes empty = {0, NULL};
    CHECK_ERROR(opal_std_bytes_at(&empty, 0), "IndexOutOfBoundsError");
    uint8_t payload[] = {0xff, 0, 1};
    struct OpalBytes data = {sizeof(payload), payload};
    CHECK_ERROR(opal_std_bytes_at(&data, -1), "IndexOutOfBoundsError");
    CHECK_ERROR(opal_std_bytes_at(&data, 3), "IndexOutOfBoundsError");
    CHECK_ERROR(opal_std_bytes_at(&data, INT64_MAX), "IndexOutOfBoundsError");
    assert(opal_std_bytes_find_index_or(&data, 2, INT64_MIN) == INT64_MIN);
#if SIZE_MAX > UINT32_MAX
    // Reserve virtual address space only; reverse search touches one page.
    const int64_t offset = (int64_t)INT32_MAX + 1;
    size_t length = (size_t)offset + 1;
    uint8_t *page = mmap(NULL, length, PROT_READ | PROT_WRITE,
                         MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (page != MAP_FAILED) {
        struct OpalBytes wide = {length, page};
        page[offset] = 255;
        assert(opal_std_bytes_find_last_index_or(&wide, 255, -1) == offset);
        OpalByteResult last = opal_std_bytes_at(&wide, offset);
        assert(!last.error && last.value == 255);
        assert(munmap(page, length) == 0);
    }
#endif
}

int main(void) {
    check_binary_bounds();
    CHECK_ERROR(opal_std_file_size_sync("denied"), "PermissionDeniedError");
    CHECK_ERROR(opal_std_file_size_sync("unavailable"), "MetadataUnavailableError");
    opal_rc_debug_reset_counters_for_test();
    check_split();
    char wide[81];
    memset(wide, ',', 80);
    wide[80] = 0;
    fail_field = 81;
    CHECK_ERROR(opal_std_string_split(wide, ","), "AllocationFailureError");
    balanced();
    opal_test_fail_next_allocation_for_test();
    CHECK_ERROR(opal_std_string_repeat("", -1), "StringEmptyInputError");
    CHECK_ERROR(opal_std_string_repeat("", 0), "StringEmptyInputError");
    CHECK_ERROR(opal_std_string_repeat("a", -1), "StringNegativeCountError");
    CHECK_ERROR(opal_std_string_strip_prefix("", ""), "StringEmptyInputError");
    CHECK_ERROR(opal_std_string_strip_suffix("", "x"), "StringEmptyInputError");
    CHECK_ERROR(opal_std_string_strip_prefix("x", ""), "StringEmptySearchTextError");
    CHECK_ERROR(opal_std_string_strip_suffix("x", ""), "StringEmptySearchTextError");
    CHECK_ERROR(opal_std_string_split("", ""), "StringEmptyInputError");
    CHECK_ERROR(opal_std_string_split("a", ""), "StringEmptySearchTextError");
    CHECK_ERROR(opal_std_string_split_whitespace(""), "StringEmptyInputError");
    CHECK_ERROR(opal_std_string_replace_all("", "", ""), "StringEmptyInputError");
    CHECK_ERROR(opal_std_string_replace_all("x", "", "a"), "StringEmptySearchTextError");
    // Validation must not have consumed the pending allocation failure.
    CHECK_ERROR(opal_std_string_strip_suffix("abc", "x"), "AllocationFailureError");
    CHECK_ERROR(opal_std_string_repeat("abc", INT64_MAX), "AllocationFailureError");
    balanced();
    return 0;
}
