/* The count and fill passes use identical delimiter semantics. Only fully
 * initialized fields enter the private array's owned prefix. */
typedef enum { OPAL_FIELDS_LITERAL, OPAL_FIELDS_LINES, OPAL_FIELDS_WORDS } OpalFieldMode;
typedef struct {
    OpalFieldMode mode;
    const char *separator;
    OpalSearchPoll poll;
    void *array;
    size_t count;
    const char *error;
} OpalFieldPass;

static int opal_field_emit(OpalFieldPass *pass, const char *start, const char *end) {
    if (pass->count == SIZE_MAX / sizeof(char *) || pass->count == INT64_MAX) {
        pass->error = "AllocationFailureError";
        return 0;
    }
    if (pass->array) {
        FsStringResult field = {NULL, NULL};
        opal_text_slice(&field, start, (size_t)(end - start), pass->poll);
        if (!field.value) {
            pass->error = field.error;
            return 0;
        }
        char **fields = opal_array_data(pass->array, _Alignof(char *));
        fields[pass->count] = field.value;
        opal_array_set_len(pass->array, pass->count + 1);
    }
    ++pass->count;
    return 1;
}

static int opal_field_pass(OpalFieldPass *pass, const char *text) {
    const char *start = text;
    unsigned budget = 0;
    while (*text) {
        size_t width = 1;
        int delimiter;
        if (pass->mode == OPAL_FIELDS_WORDS) {
            uint32_t scalar;
            int valid = opal_field_scalar(text, pass->poll, &budget, &scalar, &width);
            if (valid < 0) return 0;
            delimiter = valid && opal_is_unicode_white_space(scalar);
        } else if (pass->mode == OPAL_FIELDS_LINES) {
            if (opal_search_stopped(pass->poll, &budget)) return 0;
            delimiter = *text == '\r' || *text == '\n';
            if (*text == '\r') {
                if (opal_search_stopped(pass->poll, &budget)) return 0;
                if (text[1] == '\n') width = 2;
            }
        } else {
            size_t matched = 0;
            while (pass->separator[matched]) {
                if (opal_search_stopped(pass->poll, &budget)) return 0;
                if (text[matched] != pass->separator[matched]) break;
                ++matched;
            }
            delimiter = !pass->separator[matched];
            if (delimiter) width = matched;
        }
        if (delimiter) {
            if ((start != text || pass->mode != OPAL_FIELDS_WORDS) && !opal_field_emit(pass, start, text)) return 0;
            start = text + width;
        }
        text += width;
    }
    if (start == text && pass->mode != OPAL_FIELDS_LITERAL) return 1;
    return opal_field_emit(pass, start, text);
}

static void opal_split_scheduled(OpalSplitResult *out, const char *text, OpalFieldPass pass) {
    *out = (OpalSplitResult){NULL, NULL};
    if (pass.mode != OPAL_FIELDS_LINES && !*text) out->error = "StringEmptyInputError";
    else if (pass.separator && !*pass.separator) out->error = "StringEmptySearchTextError";
    if (out->error) return;
    if (!opal_field_pass(&pass, text)) {
        out->error = pass.error;
        return;
    }
    pass.array = opal_std_array_reserve_private(sizeof(char *), _Alignof(char *), 0, pass.count, drop_split_lines);
    if (!pass.array) {
        out->error = "AllocationFailureError";
        return;
    }
    pass.count = 0;
    if (!opal_field_pass(&pass, text)) {
        /* Do not allocate a spill stack while rolling back allocation failure. */
        char **fields = opal_array_data(pass.array, _Alignof(char *));
        while (pass.count) {
            opal_array_set_len(pass.array, --pass.count);
            opal_string_release(fields[pass.count]);
        }
        opal_rc_dec(pass.array);
        out->error = pass.error;
        return;
    }
    out->value = pass.array;
}

void opal_std_string_split_chunked(OpalSplitResult *out, const char *text, const char *separator, OpalSearchPoll poll) {
    opal_split_scheduled(out, text, (OpalFieldPass){.mode = OPAL_FIELDS_LITERAL, .separator = separator, .poll = poll});
}

void opal_std_string_split_lines_chunked(OpalSplitResult *out, const char *text, OpalSearchPoll poll) {
    opal_split_scheduled(out, text, (OpalFieldPass){.mode = OPAL_FIELDS_LINES, .poll = poll});
}

void opal_std_string_split_whitespace_chunked(OpalSplitResult *out, const char *text, OpalSearchPoll poll) {
    opal_split_scheduled(out, text, (OpalFieldPass){.mode = OPAL_FIELDS_WORDS, .poll = poll});
}
