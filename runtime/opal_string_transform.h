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
