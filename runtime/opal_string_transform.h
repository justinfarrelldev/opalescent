/* A sizing pass and an identical construction pass share the same bounded
 * walk. Neither publishes a partial string or calls back into source code. */
typedef struct {
    char *storage;
    size_t used;
    OpalSearchPoll poll;
    unsigned budget;
    const char *error;
} OpalTextPass;

static int opal_text_put(OpalTextPass *pass, char byte) {
    if (opal_search_stopped(pass->poll, &pass->budget)) return 0;
    if (pass->used == SIZE_MAX - 1) {
        pass->error = "AllocationFailureError";
        return 0;
    }
    if (pass->storage) pass->storage[pass->used] = byte;
    ++pass->used;
    return 1;
}

static int opal_text_append(OpalTextPass *pass, const char *text) {
    while (*text) {
        if (!opal_text_put(pass, *text++)) return 0;
    }
    return 1;
}

/* Allocate only after the boundaries are known. Copies may split a scalar
 * between polls because the private bytes remain invisible until complete. */
static void opal_text_slice(FsStringResult *out, const char *text, size_t length, OpalSearchPoll poll) {
    char *storage = opal_std_string_alloc_private(length + 1);
    if (!storage) {
        out->error = "AllocationFailureError";
        return;
    }
    OpalTextPass pass = {.poll = poll, .storage = storage};
    for (size_t i = 0; i < length; ++i) {
        if (!opal_text_put(&pass, text[i])) {
            opal_string_release(storage);
            return;
        }
    }
    storage[length] = '\0';
    out->value = storage;
}

/* Reserve a complete scalar before decoding. Invalid sequences consume one
 * byte but the validator may already have examined up to four. */
static int opal_field_scalar(const char *text, OpalSearchPoll poll, unsigned *budget,
                             uint32_t *scalar, size_t *width) {
    if (*budget < 4) {
        if (poll && poll()) return -1;
        *budget = OPAL_SCALAR_SCAN_BYTES;
    }
    int valid = opal_utf8_decode_scalar((const unsigned char *)text, scalar, width);
    if (!valid) *width = 1;
    *budget -= valid ? (unsigned)*width : 4;
    return valid;
}

/* Preserve string_length's byte-start count, including unvalidated argv.
 * Prefix extraction stops at the first malformed scalar; suffix extraction
 * instead locates the requested start and preserves all remaining bytes. */
static void opal_take_edge(FsStringResult *out, const char *text, int64_t count, int suffix, OpalSearchPoll poll) {
    *out = (FsStringResult){NULL, NULL};
    if (count < 0) {
        out->error = "StringNegativeCountError";
        return;
    }
    const char *end = text;
    int64_t length = 0;
    unsigned budget = 0;
    while (*end) {
        if (opal_search_stopped(poll, &budget)) return;
        if (opal_utf8_is_scalar_start((unsigned char)*end)) ++length;
        ++end;
    }
    if (count > length) {
        out->error = "StringRangeOutOfBoundsError";
        return;
    }
    const char *cursor = text;
    if (suffix && count) {
        int64_t skip = length - count;
        while (cursor < end) {
            if (opal_search_stopped(poll, &budget)) return;
            if (opal_utf8_is_scalar_start((unsigned char)*cursor) && skip-- == 0) break;
            ++cursor;
        }
        text = cursor;
    } else {
        for (int64_t i = 0; i < count; ++i) {
            uint32_t scalar;
            size_t width;
            int valid = opal_field_scalar(cursor, poll, &budget, &scalar, &width);
            if (valid < 0) return;
            if (!valid) break;
            cursor += width;
        }
        end = cursor;
    }
    opal_text_slice(out, text, (size_t)(end - text), poll);
}

void opal_std_string_take_prefix_chunked(FsStringResult *out, const char *text, int64_t count, OpalSearchPoll poll) {
    opal_take_edge(out, text, count, 0, poll);
}

void opal_std_string_take_suffix_chunked(FsStringResult *out, const char *text, int64_t count, OpalSearchPoll poll) {
    opal_take_edge(out, text, count, 1, poll);
}

typedef enum { OPAL_TRIM_LEFT, OPAL_TRIM_RIGHT, OPAL_TRIM_BOTH } OpalTrimMode;

static void opal_trim_edges(FsStringResult *out, const char *text, OpalTrimMode mode, OpalSearchPoll poll) {
    *out = (FsStringResult){NULL, NULL};
    const char *first = NULL, *last = text, *cursor = text;
    unsigned budget = 0;
    while (*cursor) {
        uint32_t scalar;
        size_t width;
        int valid = opal_field_scalar(cursor, poll, &budget, &scalar, &width);
        if (valid < 0) return;
        if (!valid && mode == OPAL_TRIM_BOTH) {
            /* The legacy two-sided trim returns the entire malformed tail. */
            first = cursor;
            while (*cursor) {
                if (opal_search_stopped(poll, &budget)) return;
                ++cursor;
            }
            last = cursor;
            break;
        }
        if (!valid || !opal_is_unicode_white_space(scalar)) {
            if (!first) first = cursor;
            last = cursor + width;
        }
        cursor += width;
    }
    if (mode == OPAL_TRIM_RIGHT) first = text;
    if (mode == OPAL_TRIM_LEFT) last = cursor;
    if (!first) first = last;
    opal_text_slice(out, first, (size_t)(last - first), poll);
}

void opal_std_string_trim_leading_whitespace_chunked(FsStringResult *out, const char *text, OpalSearchPoll poll) {
    opal_trim_edges(out, text, OPAL_TRIM_LEFT, poll);
}

void opal_std_string_trim_trailing_whitespace_chunked(FsStringResult *out, const char *text, OpalSearchPoll poll) {
    opal_trim_edges(out, text, OPAL_TRIM_RIGHT, poll);
}

void opal_std_string_trim_whitespace_chunked(FsStringResult *out, const char *text, OpalSearchPoll poll) {
    opal_trim_edges(out, text, OPAL_TRIM_BOTH, poll);
}

static void opal_strip_edge(FsStringResult *out, const char *text, const char *pattern,
                            int suffix, OpalSearchPoll poll) {
    *out = (FsStringResult){NULL, opal_pattern_error(text, pattern)};
    if (out->error) return;
    unsigned budget = 0;
    size_t length = 0, width = 0;
    while (text[length]) {
        if (opal_search_stopped(poll, &budget)) return;
        ++length;
    }
    while (width < length && pattern[width]) {
        if (opal_search_stopped(poll, &budget)) return;
        ++width;
    }
    if (!pattern[width]) {
        const char *edge = suffix ? text + (length - width) : text;
        size_t matched = 0;
        while (matched < width) {
            if (opal_search_stopped(poll, &budget)) return;
            if (edge[matched] != pattern[matched]) break;
            ++matched;
        }
        if (matched == width) {
            if (!suffix) text += width;
            length -= width;
        }
    }
    opal_text_slice(out, text, length, poll);
}

void opal_std_string_strip_prefix_chunked(FsStringResult *out, const char *text,
                                          const char *prefix, OpalSearchPoll poll) {
    opal_strip_edge(out, text, prefix, 0, poll);
}

void opal_std_string_strip_suffix_chunked(FsStringResult *out, const char *text,
                                          const char *suffix, OpalSearchPoll poll) {
    opal_strip_edge(out, text, suffix, 1, poll);
}

typedef struct { const char *text, *needle, *replacement; } OpalReplaceInputs;
typedef struct { const char *const *values; size_t count; const char *separator; } OpalJoinInputs;

static int opal_join_pass(OpalTextPass *pass, const void *input) {
    const OpalJoinInputs *join = input;
    for (size_t i = 0; i < join->count; ++i) {
        /* Even an empty element with an empty separator costs a step. */
        if (opal_search_stopped(pass->poll, &pass->budget)) return 0;
        if (i && join->separator && !opal_text_append(pass, join->separator)) return 0;
        if (join->values[i] && !opal_text_append(pass, join->values[i])) return 0;
    }
    return 1;
}

static int opal_replace_pass(OpalTextPass *pass, const void *input) {
    const OpalReplaceInputs *replace = input;
    const char *text = replace->text, *needle = replace->needle;
    while (*text) {
        size_t matched = 0;
        while (needle[matched]) {
            if (opal_search_stopped(pass->poll, &pass->budget)) return 0;
            if (needle[matched] != text[matched]) break;
            ++matched;
        }
        if (!needle[matched]) {
            if (!opal_text_append(pass, replace->replacement)) return 0;
            text += matched;
        } else if (!opal_text_put(pass, *text++)) return 0;
    }
    return 1;
}

static void opal_build_text(FsStringResult *out, const void *input, OpalSearchPoll poll,
                            int (*visit)(OpalTextPass *, const void *)) {
    *out = (FsStringResult){NULL, NULL};
    OpalTextPass sizing = {.poll = poll};
    if (!visit(&sizing, input)) {
        out->error = sizing.error;
        return;
    }
    char *storage = opal_std_string_alloc_private(sizing.used + 1);
    if (!storage) {
        out->error = "AllocationFailureError";
        return;
    }
    OpalTextPass writing = {.storage = storage, .poll = poll};
    if (!visit(&writing, input)) {
        opal_string_release(storage);
        out->error = writing.error;
        return;
    }
    storage[writing.used] = '\0';
    out->value = storage;
}

typedef struct { const char *text; int uppercase; } OpalCaseInput;

static int opal_case_pass(OpalTextPass *pass, const void *input) {
    const OpalCaseInput *value = input;
    for (const char *p = value->text; *p; ++p) {
        char byte = *p;
        if (value->uppercase && byte >= 'a' && byte <= 'z') byte -= 'a' - 'A';
        if (!value->uppercase && byte >= 'A' && byte <= 'Z') byte += 'a' - 'A';
        if (!opal_text_put(pass, byte)) return 0;
    }
    return 1;
}

void opal_std_string_to_ascii_lowercase_chunked(FsStringResult *out, const char *text, OpalSearchPoll poll) {
    OpalCaseInput input = {text, 0};
    opal_build_text(out, &input, poll, opal_case_pass);
}

void opal_std_string_to_ascii_uppercase_chunked(FsStringResult *out, const char *text, OpalSearchPoll poll) {
    OpalCaseInput input = {text, 1};
    opal_build_text(out, &input, poll, opal_case_pass);
}

void opal_std_string_replace_all_chunked(FsStringResult *out, const char *text,
                                         const char *needle, const char *replacement,
                                         OpalSearchPoll poll) {
    *out = (FsStringResult){NULL, opal_pattern_error(text, needle)};
    if (out->error) return;
    OpalReplaceInputs input = {text, needle, replacement};
    opal_build_text(out, &input, poll, opal_replace_pass);
}

/* Direct calls have already unpacked the source array into a slice. */
void opal_std_string_join_slice_chunked(FsStringResult *out, const char *const *values,
                                        int64_t count, const char *separator, OpalSearchPoll poll) {
    if (count < 0 || (!values && count)) abort();
    OpalJoinInputs input = {values, (size_t)count, separator};
    opal_build_text(out, &input, poll, opal_join_pass);
}

/* First-class calls retain the source ABI and borrow an RC array payload. */
void opal_std_string_join_chunked(FsStringResult *out, const void *array,
                                  const char *separator, OpalSearchPoll poll) {
    size_t count = opal_array_len(array);
    const char *const *values = count ? opal_array_data_const(array, _Alignof(char *)) : NULL;
    OpalJoinInputs input = {values, count, separator};
    opal_build_text(out, &input, poll, opal_join_pass);
}
