/* Compare every interval with the synchronous scalar ABI, including failures,
 * and interrupt each scan and copy chunk before the packet is published. */
#include "../runtime/opal_string.c"
#include <assert.h>

static size_t largest_fill, largest_zeroed_table;
void *__real_calloc(size_t, size_t);
void *__wrap_calloc(size_t count, size_t bytes) {
    if (count > largest_zeroed_table) largest_zeroed_table = count;
    return __real_calloc(count, bytes);
}
void *__real_memset(void *, int, size_t);
void *__wrap_memset(void *dst, int c, size_t n) {
    if (n > largest_fill) largest_fill = n;
    return __real_memset(dst, c, n);
}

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

static void check_search(const char *text, const char *needle) {
    polls = stop = 0;
    assert(opal_std_string_find_index_or_chunked(text, needle, -7, poll_range) ==
           string_find_index_or(text, needle, -7));
    assert(opal_std_string_find_last_index_or_chunked(text, needle, -7, poll_range) ==
           opal_std_string_find_last_index_or(text, needle, -7));
    assert(opal_std_string_count_chunked(text, needle, poll_range) == opal_std_string_count(text, needle));
    assert(opal_std_string_contains_chunked(text, needle, poll_range) == opal_std_string_contains(text, needle));
    assert(opal_std_string_starts_with_chunked(text, needle, poll_range) == opal_std_string_starts_with(text, needle));
    assert(opal_std_string_ends_with_chunked(text, needle, poll_range) == opal_std_string_ends_with(text, needle));
    assert(opal_std_string_equals_ignoring_ascii_case_chunked(text, needle, poll_range) ==
           opal_std_string_equals_ignoring_ascii_case(text, needle));
    ParseResultI64 expected = string_find_last_index_of_text(text, needle), actual;
    polls = 0;
    opal_std_string_find_last_index_of_text_chunked(&actual, text, needle, poll_range);
    if (expected.error) assert(actual.error && !strcmp(expected.error, actual.error));
    else assert(!actual.error && expected.value == actual.value);
    unsigned count = polls;
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        actual = (ParseResultI64){99, "poison"};
        opal_std_string_find_last_index_of_text_chunked(&actual, text, needle, poll_range);
        assert(polls == stop && !actual.error && !actual.value);
    }
}

static void check_replace(const char *text, const char *pattern) {
    const char *added = "é🙂0123456789012345678901234567890123456789";
    FsStringResult expected = opal_std_string_replace_all(text, pattern, added), actual;
    polls = stop = 0;
    opal_std_string_replace_all_chunked(&actual, text, pattern, added, poll_range);
    if (expected.error) {
        assert(!actual.value && !strcmp(expected.error, actual.error));
    } else {
        assert(!actual.error && !strcmp(expected.value, actual.value));
        opal_string_release(expected.value);
        opal_string_release(actual.value);
    }
    unsigned count = polls;
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        actual = (FsStringResult){"poison", "poison"};
        opal_std_string_replace_all_chunked(&actual, text, pattern, added, poll_range);
        assert(polls == stop && !actual.value && !actual.error && !registered_string_count);
    }
}

static void check_array_search(void) {
    void *array = opal_array_alloc(sizeof(char *), _Alignof(char *), 65, 65, NULL);
    const char **items = opal_array_data(array, _Alignof(char *));
    for (size_t i = 0; i < 64; ++i) items[i] = "";
    items[64] = "match";
    polls = stop = 0;
    assert(opal_std_string_array_find_index_or_chunked(array, "match", -7, poll_range) == 64);
    assert(polls == 3);
    for (stop = 1; stop <= 3; ++stop) {
        polls = 0;
        assert(!opal_std_string_array_contains_chunked(array, "match", poll_range));
        assert(polls == stop);
    }
    items[64] = "";
    for (stop = 0; stop <= 6; ++stop) {
        polls = 0;
        FsStringResult joined = {"poison", "poison"};
        opal_std_string_join_chunked(&joined, array, "", poll_range);
        assert(!joined.error);
        if (stop) assert(polls == stop && !joined.value);
        else {
            assert(polls == 6 && joined.value && !*joined.value);
            opal_string_release(joined.value);
        }
        assert(!registered_string_count);
    }
    opal_rc_dec(array);
}

static void check_unary(const char *text, FsStringResult (*ordinary)(const char *),
                        void (*scheduled)(FsStringResult *, const char *, OpalSearchPoll)) {
    FsStringResult expected = ordinary(text), actual;
    polls = stop = 0;
    scheduled(&actual, text, poll_range);
    assert(!expected.error && !actual.error && actual.value && !strcmp(expected.value, actual.value));
    opal_string_release(expected.value);
    opal_string_release(actual.value);
    unsigned count = polls;
    if (strlen(text) > 32) assert(count >= 2);
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        scheduled(&actual, text, poll_range);
        assert(polls == stop && !actual.value && !actual.error && !registered_string_count);
    }
}

static void check_transform(FsStringResult expected, const char *text, const char *pattern,
                            void (*transform)(FsStringResult *, const char *, const char *, OpalSearchPoll)) {
    FsStringResult actual;
    polls = stop = 0;
    transform(&actual, text, pattern, poll_range);
    if (expected.error) assert(actual.error && !strcmp(expected.error, actual.error) && !actual.value);
    else {
        assert(!actual.error && actual.value && !strcmp(expected.value, actual.value));
        opal_string_release(expected.value);
        opal_string_release(actual.value);
    }
    unsigned count = polls;
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        transform(&actual, text, pattern, poll_range);
        assert(polls == stop && !actual.value && !actual.error && !registered_string_count);
    }
}

static void check_take(const char *text, int64_t count, int suffix) {
    FsStringResult expected = suffix ? string_take_suffix(text, count) : string_take_prefix(text, count);
    FsStringResult actual;
    void (*take)(FsStringResult *, const char *, int64_t, OpalSearchPoll) = suffix
        ? opal_std_string_take_suffix_chunked : opal_std_string_take_prefix_chunked;
    polls = stop = 0;
    take(&actual, text, count, poll_range);
    if (expected.error) assert(actual.error && !strcmp(expected.error, actual.error) && !actual.value);
    else {
        assert(actual.value && !actual.error && !strcmp(expected.value, actual.value));
        opal_string_release(expected.value);
        opal_string_release(actual.value);
    }
    unsigned total = polls;
    for (stop = 1; stop <= total; ++stop) {
        polls = 0;
        take(&actual, text, count, poll_range);
        assert(polls == stop && !actual.value && !actual.error && !registered_string_count);
    }
}

static OpalSplitResult scheduled_split(const char *text, const char *separator, int lines) {
    OpalSplitResult result;
    if (lines) opal_std_string_split_lines_chunked(&result, text, poll_range);
    else if (separator) opal_std_string_split_chunked(&result, text, separator, poll_range);
    else opal_std_string_split_whitespace_chunked(&result, text, poll_range);
    return result;
}

static void check_split(const char *text, const char *separator, int lines) {
    OpalSplitResult expected = lines ? opal_string_split_lines_managed(text) : opal_split_fields(text, separator);
    polls = stop = 0;
    OpalSplitResult actual = scheduled_split(text, separator, lines);
    if (expected.error) assert(actual.error && !strcmp(expected.error, actual.error) && !actual.value);
    else {
        assert(!actual.error && actual.value && opal_array_len(actual.value) == opal_array_len(expected.value));
        char **a = opal_array_data(actual.value, _Alignof(char *));
        char **b = opal_array_data(expected.value, _Alignof(char *));
        for (size_t i = 0; i < opal_array_len(actual.value); ++i) assert(!strcmp(a[i], b[i]));
        opal_rc_dec(actual.value);
        opal_rc_dec(expected.value);
    }
    unsigned count = polls;
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        actual = scheduled_split(text, separator, lines);
        assert(polls == stop && !actual.value && !actual.error && !registered_string_count);
    }
}

static void check_registry_growth(void) {
    char lines[4097];
    memset(lines, '\n', sizeof lines - 1);
    lines[sizeof lines - 1] = 0;
    largest_zeroed_table = polls = stop = 0;
    OpalSplitResult result = scheduled_split(lines, NULL, 1);
    assert(!result.error && opal_array_len(result.value) == 4096);
    assert(registered_string_count == 4096 && largest_zeroed_table <= 32);
    char **fields = opal_array_data(result.value, _Alignof(char *));
    /* Keep alternating aliases alive while the array drops its shares. */
    char *held[2048];
    for (size_t i = 0; i < 2048; ++i) held[i] = opal_string_retain(fields[2 * i]);
    opal_rc_dec(result.value);
    assert(registered_string_count == 2048);
    for (size_t i = 0; i < 2048; ++i) {
        char *text = held[(i * 1031) % 2048];
        assert(opal_string_capacity(text) == 1 && !*text);
        assert(!opal_string_capacity(text + 1));
        assert(opal_string_alloc_reusing(text, 1) == text);
        assert(opal_string_capacity(text) == 1);
        opal_string_release(text);
    }
    assert(!registered_string_count && largest_zeroed_table <= 32);
    stop = polls - 1;
    polls = 0;
    result = scheduled_split(lines, NULL, 1);
    assert(!result.error && !result.value && !registered_string_count);
}

int main(void) {
    check_registry_growth();
    check_array_search();
    const char *splits[] = {"", "\r\n", "\n\r\r\n", "  \t ", "a　猫  b\r\n\nlast", "A\xe2\x80",
        "::::::", "::a::b::", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab", "::0123456789012345678901234567890123456789::"};
    for (size_t i = 0; i < sizeof splits / sizeof *splits; ++i) {
        check_split(splits[i], NULL, 1);
        check_split(splits[i], NULL, 0);
        check_split(splits[i], "::", 0);
        check_split(splits[i], "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab", 0);
        check_split(splits[i], "", 0);
    }
    const char *unary[] = {"", "　", " a \t b　", "ßＡZé", " A\xe2\x80", "abc\x80 " ,
        "                                 A猫bC　1234567890123456789012345678901234567890   "};
    for (size_t i = 0; i < sizeof unary / sizeof *unary; ++i) {
        for (int64_t count = -1; count <= string_length(unary[i]) + 1; ++count) {
            check_take(unary[i], count, 0);
            check_take(unary[i], count, 1);
        }
        check_unary(unary[i], opal_std_string_to_ascii_lowercase, opal_std_string_to_ascii_lowercase_chunked);
        check_unary(unary[i], opal_std_string_to_ascii_uppercase, opal_std_string_to_ascii_uppercase_chunked);
        check_unary(unary[i], opal_std_string_trim_leading_whitespace, opal_std_string_trim_leading_whitespace_chunked);
        check_unary(unary[i], opal_std_string_trim_trailing_whitespace, opal_std_string_trim_trailing_whitespace_chunked);
        check_unary(unary[i], string_trim_whitespace, opal_std_string_trim_whitespace_chunked);
    }
    /* A truncated scalar must not consume the terminator as part of a
     * whitespace character and continue beyond the input object. */
    const char *invalid[] = {"\xE2\x80", "\xC2", "\xF0\x90", "\xF0\x90\x80", "\xE2@\x80", "\xC0\xA0"};
    stop = polls = 0;
    for (size_t i = 0; i < sizeof invalid / sizeof *invalid; ++i) {
        assert(!opal_std_string_is_blank_chunked(invalid[i], poll_range));
        assert(!string_is_blank(invalid[i]));
    }
    const char *patterns[] = {"", "\x80", "A\x80", "a", "A", "ana", "bananana", "🙂🙂", "é🙂🙂é", "é", "aaa",
                              "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"};
    for (size_t i = 0; i < sizeof patterns / sizeof *patterns; ++i) {
        for (size_t j = 0; j < sizeof patterns / sizeof *patterns; ++j) {
            check_search(patterns[i], patterns[j]);
            check_replace(patterns[i], patterns[j]);
            check_transform(opal_std_string_strip_prefix(patterns[i], patterns[j]), patterns[i], patterns[j], opal_std_string_strip_prefix_chunked);
            check_transform(opal_std_string_strip_suffix(patterns[i], patterns[j]), patterns[i], patterns[j], opal_std_string_strip_suffix_chunked);
        }
    }
    const char *inputs[] = {"", "a", "é東京🙂", "\x80" "A", "\x80\x80", "0123456789012345678901234567890🙂xy"};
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
    /* Positive control: ordinary string allocation keeps its zero contract. */
    static char large[4097];
    for (size_t i = 0; i < sizeof large - 1; ++i) large[i] = 'X';
    largest_fill = 0;
    char *ordinary = opal_string_alloc(sizeof large);
    assert(largest_fill == sizeof large && ordinary[4096] == 0);
    opal_string_release(ordinary);
    largest_fill = 0;
    polls = stop = 0;
    FsStringResult copy;
    opal_std_string_range_chunked(&copy, large, 0, 4096, NULL, poll_range);
    assert(copy.value && !strcmp(large, copy.value));
    assert(largest_fill <= OPAL_SCALAR_SCAN_BYTES);
    opal_string_release(copy.value);
    assert(!registered_string_count);

    /* Reserve private capacity without clearing unpublished elements. */
    largest_fill = 0;
    void *array = opal_array_alloc(1, 1, 0, 4096, NULL);
    assert(array && largest_fill >= 4096);
    opal_rc_dec(array);
    largest_fill = 0;
    array = opal_std_array_reserve_private(1, 1, 0, 4096, NULL);
    assert(array && opal_array_len(array) == 0 && opal_array_cap(array) == 4096);
    assert(largest_fill <= OPAL_SCALAR_SCAN_BYTES);
    opal_rc_dec(array);
    assert(!opal_std_array_reserve_private(1, 1, 1, 4096, NULL));
    assert(!opal_std_array_reserve_private(8, 8, 0, SIZE_MAX, NULL));
    return 0;
}
