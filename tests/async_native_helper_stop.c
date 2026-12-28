/* Included only by the native ownership harness. In virtual time, advance
 * on the third compiler poll: the first loop header for nested helpers,
 * or the post-cleanup stop decision for a single helper with a loop. */
#include <assert.h>
static unsigned helper_checks;
static unsigned helper_stops;
static unsigned stop_at(void) {
    /* The deferred 'inner {text}' now polls on the literal, format and
     * text chunk in each of two passes. Expire at the original post-defer
     * decision, after these six checks and the helper entry/loop polls. */
    if (getenv("OPAL_EXPECT_NESTED_CLEANUP")) return 9;
    const char *path_stop = getenv("OPAL_EXPECT_PATH_STOP");
    if (path_stop) return (unsigned)strtoul(path_stop, NULL, 10);
    /* Three hex sizing chunks, three pair chunks, then two UTF-8
     * validation and two copying chunks. Interrupt each private buffer. */
    /* After six hex polls: concatenation (7–10), slice (11–12),
     * equality (13–14), and the original count (15–16). */
    const char *byte_stop = getenv("OPAL_EXPECT_BYTE_STOP");
    if (byte_stop) return (unsigned)strtoul(byte_stop, NULL, 10);
    if (getenv("OPAL_EXPECT_REPLACE_STOP")) return 5; /* second construction chunk */
    if (getenv("OPAL_EXPECT_SPLIT_STOP")) return 7; /* second field, second copy chunk */
    if (getenv("OPAL_EXPECT_TAKE_STOP")) return 9; /* second suffix copy chunk */
    if (getenv("OPAL_EXPECT_SUFFIX_STOP")) return 8; /* final indirect copy chunk */
    if (getenv("OPAL_EXPECT_TRIM_STOP")) return 16; /* indirect two-sided trim copy */
    if (getenv("OPAL_EXPECT_HEX_STOP")) return 5;
    if (getenv("OPAL_EXPECT_DECODE_STOP")) return 10;
    if (getenv("OPAL_EXPECT_ENCODE_STOP")) return 12; /* second encoding chunk */
    /* Index: helper entry, three 32-byte count chunks, two seek chunks. */
    return getenv("OPAL_EXPECT_INDEX_STOP") ? 6 : 3;
}
int32_t __wrap_opal_async_helper_poll(void) {
    if (++helper_checks == stop_at()) {
        assert(opal_current_task && opal_current_task->deadline_owner);
        assert(opal_running_queue->virtual_time);
        opal_running_queue->virtual_ms = opal_current_task->expires_at;
    }
    return opal_async_helper_poll();
}
int32_t __wrap_opal_async_take_helper_stop(void) {
    int32_t stopped = opal_async_take_helper_stop();
    if (stopped) {
        ++helper_stops;
        if (getenv("OPAL_EXPECT_NESTED_CLEANUP")) {
            const OpalAsyncSuppressed *notes = opal_current_task->suppressed;
            assert(notes && notes->count == 1 && !notes->children);
            assert(!strcmp(notes->names[0], "invalid digit 'i' in input"));
        }
    }
    return stopped;
}
__attribute__((destructor)) static void check_unwind(void) {
    assert(helper_stops == 1);
    const char *byte_stop = getenv("OPAL_EXPECT_BYTE_STOP");
    if (byte_stop) assert(helper_checks == 8 || helper_checks == 12 || helper_checks == 16);
    if (getenv("OPAL_EXPECT_LAZY_RETRY")) {
        assert(helper_checks > stop_at()); /* A fresh initializer actually ran. */
    } else {
        assert(helper_checks == stop_at());
    }
}
