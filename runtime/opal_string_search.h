/* Scheduled text queries borrow both inputs. A stop leaves only scalar
 * placeholders; generated code retires operands before delivering it. */
typedef int32_t (*OpalSearchPoll)(void);
typedef enum { OPAL_FIRST_MATCH, OPAL_LAST_MATCH, OPAL_CONTAINS, OPAL_DISJOINT_COUNT } OpalSearchMode;

/* Charge the first comparison at every candidate, including unsuccessful
 * ones, and every further byte examined inside a partial match. Do not use
 * strlen/strncmp or rescan the prefix to convert a byte index to scalars. */
static int opal_search_stopped(OpalSearchPoll poll, unsigned *budget) {
    if (!*budget) {
        if (poll && poll()) return 1;
        *budget = OPAL_SCALAR_SCAN_BYTES;
    }
    --*budget;
    return 0;
}

/* A single budget spans elements. Charge the terminator or first mismatch
 * too, so neither repeated empty strings nor one huge prefix evade polls. */
int64_t opal_std_string_array_find_index_or_chunked(const void *values, const char *value,
                                                     int64_t fallback, OpalSearchPoll poll) {
    size_t count = opal_array_len(values);
    if (!count) return fallback;
    const char *const *items = opal_array_data_const(values, _Alignof(char *));
    unsigned budget = 0;
    for (size_t i = 0; i < count; ++i) {
        for (size_t j = 0; ; ++j) {
            if (opal_search_stopped(poll, &budget)) return fallback;
            if (items[i][j] != value[j]) break;
            if (!value[j]) return (int64_t)i;
        }
    }
    return fallback;
}

_Bool opal_std_string_array_contains_chunked(const void *values, const char *value, OpalSearchPoll poll) {
    return opal_std_string_array_find_index_or_chunked(values, value, -1, poll) >= 0;
}

static int64_t opal_search_text(const char *text, const char *needle, OpalSearchMode mode,
                                int64_t fallback, OpalSearchPoll poll, int *stopped) {
    if (!*needle) return fallback;
    unsigned budget = 0;
    int64_t result = fallback, scalar = 0;
    while (*text) {
        if (opal_search_stopped(poll, &budget)) goto interrupted;
        /* Index helpers report scalar positions. Literal contains/count
         * match raw bytes like strstr, including unvalidated argv data. */
        if ((mode == OPAL_FIRST_MATCH || mode == OPAL_LAST_MATCH) &&
            !opal_utf8_is_scalar_start((unsigned char)*text)) {
            ++text;
            continue;
        }
        size_t matched = 0;
        while (needle[matched]) {
            if (matched && opal_search_stopped(poll, &budget)) goto interrupted;
            if (text[matched] != needle[matched]) break;
            ++matched;
        }
        if (!needle[matched]) {
            if (mode == OPAL_FIRST_MATCH || mode == OPAL_CONTAINS) return scalar;
            if (mode == OPAL_DISJOINT_COUNT) {
                ++result;
                text += matched;
                continue;
            }
            result = scalar;
        }
        ++scalar;
        ++text;
    }
    return result;
interrupted:
    if (stopped) *stopped = 1;
    return fallback;
}

int64_t opal_std_string_find_index_or_chunked(const char *text, const char *needle,
                                              int64_t fallback, OpalSearchPoll poll) {
    return opal_search_text(text, needle, OPAL_FIRST_MATCH, fallback, poll, NULL);
}

int64_t opal_std_string_find_last_index_or_chunked(const char *text, const char *needle,
                                                   int64_t fallback, OpalSearchPoll poll) {
    return opal_search_text(text, needle, OPAL_LAST_MATCH, fallback, poll, NULL);
}

void opal_std_string_find_last_index_of_text_chunked(ParseResultI64 *out, const char *text,
                                                     const char *needle, OpalSearchPoll poll) {
    if (!*needle) {
        *out = (ParseResultI64){0, "StringEmptySearchTextError"};
        return;
    }
    int stopped = 0;
    const int64_t position = opal_search_text(text, needle, OPAL_LAST_MATCH, -1, poll, &stopped);
    if (stopped) {
        *out = (ParseResultI64){0, NULL};
        return;
    }
    *out = position < 0 ? (ParseResultI64){0, "StringPatternNotFoundError"}
                        : (ParseResultI64){position, NULL};
}

_Bool opal_std_string_contains_chunked(const char *text, const char *needle, OpalSearchPoll poll) {
    return opal_search_text(text, needle, OPAL_CONTAINS, -1, poll, NULL) >= 0;
}

int64_t opal_std_string_count_chunked(const char *text, const char *needle, OpalSearchPoll poll) {
    return opal_search_text(text, needle, OPAL_DISJOINT_COUNT, 0, poll, NULL);
}

_Bool opal_std_string_starts_with_chunked(const char *text, const char *prefix, OpalSearchPoll poll) {
    unsigned budget = 0;
    while (*prefix) {
        if (opal_search_stopped(poll, &budget) || *text++ != *prefix++) return 0;
    }
    return 1;
}

_Bool opal_std_string_ends_with_chunked(const char *text, const char *suffix, OpalSearchPoll poll) {
    unsigned budget = 0;
    size_t length = 0, tail = 0;
    while (text[length]) {
        if (opal_search_stopped(poll, &budget)) return 0;
        ++length;
    }
    budget = 0;
    while (suffix[tail]) {
        if (opal_search_stopped(poll, &budget)) return 0;
        ++tail;
    }
    return length >= tail && opal_std_string_starts_with_chunked(text + (length - tail), suffix, poll);
}

_Bool opal_std_string_is_ascii_chunked(const char *text, OpalSearchPoll poll) {
    unsigned budget = 0;
    while (*text) {
        if (opal_search_stopped(poll, &budget) || (unsigned char)*text++ >= 128) return 0;
    }
    return 1;
}

_Bool opal_std_string_is_ascii_digits_chunked(const char *text, OpalSearchPoll poll) {
    if (!*text) return 0;
    unsigned budget = 0;
    for (; *text; ++text) {
        if (opal_search_stopped(poll, &budget) || *text < '0' || *text > '9') return 0;
    }
    return 1;
}

_Bool opal_std_string_equals_ignoring_ascii_case_chunked(const char *left, const char *right,
                                                        OpalSearchPoll poll) {
    unsigned budget = 0;
    while (*left) {
        if (opal_search_stopped(poll, &budget) || opal_ascii_lower(*left++) != opal_ascii_lower(*right++)) return 0;
    }
    return !*right;
}
