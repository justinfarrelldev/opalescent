// Link separately from generated programs to drive failure paths precisely.
#include "opal_runtime.h"
#include "opal_rc.h"
#include <assert.h>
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

static void check_split(int whitespace) {
    for (size_t i = 0; i <= 4; ++i) {
        if (!i) opal_test_fail_next_allocation_for_test();
        fail_field = i;
        OpalSplitResult result = whitespace ? opal_std_string_split_whitespace(" a  b c d ")
                                            : opal_std_string_split(",a,b,", ",");
        assert(!result.value && result.error && !strcmp(result.error, "AllocationFailureError"));
        assert(!fail_field);
        balanced();
    }
}

#define CHECK_ERROR(call, expected) do { \
    const char *error = (call).error; \
    assert(error && !strcmp(error, expected)); \
} while (0)

int main(void) {
    opal_rc_debug_reset_counters_for_test();
    check_split(0);
    check_split(1);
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
