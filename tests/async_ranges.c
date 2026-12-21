/* Compare every interval with the synchronous scalar ABI, including failures,
 * and interrupt each scan and copy chunk before the packet is published. */
#include "../runtime/opal_string.c"
#include <assert.h>

static unsigned stop, polls;
static int32_t poll_range(void) { return ++polls == stop; }

static void check(FsStringResult expected, const char *text, int64_t first,
                  int64_t last, const char *replacement) {
    FsStringResult actual;
    polls = stop = 0;
    opal_std_string_range_chunked(&actual, text, first, last, replacement, poll_range);
    if (expected.error) {
        assert(!actual.value && actual.error && !strcmp(expected.error, actual.error));
    } else {
        assert(!actual.error && actual.value && !strcmp(expected.value, actual.value));
        opal_string_release(expected.value);
        opal_string_release(actual.value);
    }
    unsigned count = polls;
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        actual = (FsStringResult){"poison", "poison"};
        opal_std_string_range_chunked(&actual, text, first, last, replacement, poll_range);
        assert(polls == stop && !actual.value && !actual.error);
    }
    assert(registered_string_count == 0);
}

int main(void) {
    const char *inputs[] = {"", "a", "é東京🙂", "0123456789012345678901234567890🙂xy"};
    const char *added = "0123456789012345678901234567890東京";
    for (size_t i = 0; i < sizeof inputs / sizeof *inputs; ++i) {
        const char *text = inputs[i];
        int64_t limit = string_length(text) + 1;
        for (int64_t a = -1; a <= limit; ++a) {
            check(string_insert_at(text, a, added), text, a, a, added);
            for (int64_t b = -1; b <= limit; ++b) {
                check(string_extract_range(text, a, b), text, a, b, NULL);
                check(string_delete_range(text, a, b), text, a, b, "");
                check(string_replace_range(text, a, b, added), text, a, b, added);
            }
        }
    }
    return 0;
}
