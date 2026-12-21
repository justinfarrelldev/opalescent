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

static int opal_replace_pass(OpalTextPass *pass, const char *text,
                             const char *needle, const char *replacement) {
    while (*text) {
        size_t matched = 0;
        while (needle[matched]) {
            if (opal_search_stopped(pass->poll, &pass->budget)) return 0;
            if (needle[matched] != text[matched]) break;
            ++matched;
        }
        if (!needle[matched]) {
            if (!opal_text_append(pass, replacement)) return 0;
            text += matched;
        } else if (!opal_text_put(pass, *text++)) return 0;
    }
    return 1;
}

void opal_std_string_replace_all_chunked(FsStringResult *out, const char *text,
                                         const char *needle, const char *replacement,
                                         OpalSearchPoll poll) {
    *out = (FsStringResult){NULL, opal_pattern_error(text, needle)};
    if (out->error) return;
    OpalTextPass sizing = {.poll = poll};
    if (!opal_replace_pass(&sizing, text, needle, replacement)) {
        out->error = sizing.error;
        return;
    }
    char *storage = opal_std_string_alloc_private(sizing.used + 1);
    if (!storage) {
        out->error = "AllocationFailureError";
        return;
    }
    OpalTextPass writing = {.storage = storage, .poll = poll};
    if (!opal_replace_pass(&writing, text, needle, replacement)) {
        opal_string_release(storage);
        out->error = writing.error;
        return;
    }
    storage[writing.used] = '\0';
    out->value = storage;
}
