#include "../runtime/opal_portability.h"
#include "../runtime/opal_error.c"
#include "../runtime/opal_fs.c"
#include "../runtime/opal_isolated_value_impl.h"
#include <assert.h>

static size_t allocations, fail_at = SIZE_MAX;
/* Wrap the libc calls so allocations made inside opal_rc.c, including
 * growth of its drop stack, are counted and can fail as well. */
void *__real_malloc(size_t size);
void *__real_calloc(size_t count, size_t size);
void *__wrap_malloc(size_t size) {
    return allocations++ == fail_at ? NULL : __real_malloc(size);
}
void *__wrap_calloc(size_t count, size_t size) {
    return allocations++ == fail_at ? NULL : __real_calloc(count, size);
}

static void values_roundtrip(void) {
    const uint8_t types[] = {OPAL_ISOLATED_VOID, OPAL_ISOLATED_BOOL, OPAL_ISOLATED_I8,
        OPAL_ISOLATED_I16, OPAL_ISOLATED_I32, OPAL_ISOLATED_I64, OPAL_ISOLATED_U8,
        OPAL_ISOLATED_U16, OPAL_ISOLATED_U32, OPAL_ISOLATED_U64, OPAL_ISOLATED_F32,
        OPAL_ISOLATED_F64, OPAL_ISOLATED_TEXT, OPAL_ISOLATED_TEXT};
    enum { count = sizeof(types) };
    const uint64_t words[count] = {0, 1, 0x80, 0xfffe, 0x80000000, UINT64_C(1) << 63,
        UINT8_MAX, UINT16_MAX, UINT32_MAX, UINT64_MAX, 0x7fc04321, UINT64_C(1) << 63, 0, 9};
    const char *texts[count] = {[12] = "", [13] = "é🙂東"};
    uint8_t bytes[100];
    uint64_t size, measured, decoded[count] = {0};
    char *owned[count] = {0};
    assert(opal_isolated_text_size(texts[13]) == 9);
    assert(opal_isolated_text_size(NULL) == UINT64_MAX);
    assert(opal_isolated_values_encode(types, words, texts, count, NULL, sizeof(bytes), &measured));
    assert(opal_isolated_values_encode(types, words, texts, count, bytes, measured, &size));
    assert(size == measured);
    assert(!memcmp(bytes, (uint8_t[]){OPAL_ISOLATED_VOID, OPAL_ISOLATED_BOOL, 1,
        OPAL_ISOLATED_I8, 0x80, OPAL_ISOLATED_I16, 0xff, 0xfe}, 8));
    assert(opal_isolated_values_decode(bytes, size, types, count, decoded, owned));
    memset(bytes, 0, size);
    assert(!memcmp(decoded, words, sizeof(words)));
    for (size_t i = 0; i < count; ++i) {
        if (texts[i]) assert(owned[i] && !strcmp(owned[i], texts[i]) && owned[i] != texts[i]);
        else assert(!owned[i]);
        opal_string_release(owned[i]);
    }
    assert(!opal_isolated_values_encode(types, words, texts, count, bytes, measured - 1, &size));
    assert(size == 0);
    assert(opal_isolated_values_encode(NULL, NULL, NULL, 0, NULL, 0, &size) && !size);
    assert(opal_isolated_values_decode(NULL, 0, NULL, 0, NULL, NULL));
    assert(!opal_isolated_values_decode(bytes, 1, NULL, 0, NULL, NULL));
}

static void rejected_values(const uint8_t *bytes, uint64_t size, const uint8_t *types, uint64_t count) {
    uint64_t words[2] = {0};
    char *texts[2] = {0};
    assert(!opal_isolated_values_decode(bytes, size, types, count, words, texts));
    assert(!words[0] && !words[1] && !texts[0] && !texts[1]);
}

static void values_malformed(void) {
    const uint8_t types[] = {OPAL_ISOLATED_TEXT, OPAL_ISOLATED_BOOL};
    const uint8_t valid[] = {OPAL_ISOLATED_TEXT, 0, 0, 0, 1, 'A', OPAL_ISOLATED_BOOL, 1, 99};
    for (uint64_t size = 0; size < sizeof(valid) - 1; ++size) rejected_values(valid, size, types, 2);
    rejected_values(valid, sizeof(valid), types, 2);
    rejected_values(valid, sizeof(valid) - 1, (uint8_t[]){OPAL_ISOLATED_TEXT, OPAL_ISOLATED_U8}, 2);
    rejected_values(valid, OPAL_ISOLATED_PACKET_LIMIT + 1, types, 2);
    rejected_values(valid, sizeof(valid), types, UINT64_MAX);
    rejected_values((uint8_t[]){OPAL_ISOLATED_BOOL, 2}, 2, types + 1, 1);
    rejected_values((uint8_t[]){0}, 1, (uint8_t[]){0}, 1);
    uint8_t bad[] = {OPAL_ISOLATED_TEXT, 0, 0, 0, 4, 0, 0, 0, 0};
    const uint8_t invalid[][4] = {{'a', 0, 'b', 'c'}, {0xc0, 0x80, 'x', 'x'},
        {0xed, 0xa0, 0x80, 'x'}, {0xf4, 0x90, 0x80, 0x80}, {'x', 'x', 0xf0, 0x9f}};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(*invalid); ++i) {
        memcpy(bad + 5, invalid[i], 4);
        rejected_values(bad, sizeof(bad), types, 1);
        uint64_t size;
        assert(!opal_isolated_values_encode(types, (uint64_t[]){4},
            (const char *[]){(const char *)invalid[i]}, 1, NULL, 10, &size));
        assert(!size);
    }
    assert(!opal_isolated_values_encode((uint8_t[]){OPAL_ISOLATED_I8}, (uint64_t[]){256},
        (const char *[]){NULL}, 1, NULL, 10, &(uint64_t){0}));
    memset(bad + 1, 0xff, 4);
    rejected_values(bad, sizeof(bad), types, 1);
}

static void value_limit_and_allocation_rollback(void) {
    const uint8_t types[] = {OPAL_ISOLATED_TEXT, OPAL_ISOLATED_TEXT};
    const uint8_t pair[] = {OPAL_ISOLATED_TEXT, 0, 0, 0, 1, 'x', OPAL_ISOLATED_TEXT, 0, 0, 0, 1, 'y'};
    const size_t before = opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS);
    const size_t start = allocations;
    uint64_t word = 0;
    char *first = NULL;
    assert(opal_isolated_values_decode(pair, sizeof(pair) / 2, types, 1, &word, &first));
    const size_t prefix_allocations = allocations - start;
    opal_string_release(first);
    fail_at = allocations + prefix_allocations; /* Fail after the first text owns a share. */
    rejected_values(pair, sizeof(pair), types, 2);
    fail_at = SIZE_MAX;
    assert(opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS) == before);

    char *text = malloc(OPAL_ISOLATED_PACKET_LIMIT + 1);
    assert(text);
    memset(text, 'x', OPAL_ISOLATED_PACKET_LIMIT);
    text[OPAL_ISOLATED_PACKET_LIMIT] = 0;
    assert(opal_isolated_text_size(text) == UINT64_MAX);
    uint64_t size;
    uint64_t length = OPAL_ISOLATED_PACKET_LIMIT - 5;
    assert(opal_isolated_values_encode(types, &length, (const char *[]){text}, 1,
        NULL, OPAL_ISOLATED_PACKET_LIMIT, &size) && size == OPAL_ISOLATED_PACKET_LIMIT);
    ++length;
    assert(!opal_isolated_values_encode(types, &length, (const char *[]){text}, 1,
        NULL, OPAL_ISOLATED_PACKET_LIMIT, &size) && !size);
    free(text);
}

static void error_roundtrip(void) {
    char *primary = opal_error_source("Failed", "app.Startup");
    char *cause = opal_error_source("Failed", "app.Storage");
    char *other = opal_error_new("Secondary");
    char *chain = opal_error_attach_cause(primary, cause);
    char *error = opal_error_attach_cause(chain, other);
    error = opal_error_supervised(error, "worker é", "parent", "here");
    opal_error_find_meta(error)->truncation.bytes = 1;
    uint8_t bytes[1024];
    uint64_t size, measured;
    assert(opal_isolated_error_encode(error, NULL, NULL, sizeof(bytes), &measured));
    assert(opal_isolated_error_encode(error, NULL, bytes, measured, &size) && size == measured);
    assert(!opal_isolated_error_encode(error, "ParseError", NULL, sizeof(bytes), &measured));
    assert(!measured);
    opal_string_release(primary);
    opal_string_release(cause);
    opal_string_release(other);
    opal_string_release(chain);
    opal_string_release(error);

    char *decoded = NULL;
    const OpalIsolatedErrorType expected[] = {{NULL, "Secondary"}, {"app.Startup", "Failed"}};
    assert(!opal_isolated_error_decode(bytes, size, &(OpalIsolatedErrorType){"app.Storage", "Failed"},
        1, NULL, &decoded) && !decoded);
    assert(!opal_isolated_error_decode(bytes, size, &(OpalIsolatedErrorType){NULL, "Failed"},
        1, NULL, &decoded) && !decoded);
    for (uint64_t i = 0; i < size; ++i)
        assert(!opal_isolated_error_decode(bytes, i, expected, 2, NULL, &decoded) && !decoded);
    assert(!opal_isolated_error_decode(bytes, size + 1, expected, 2, NULL, &decoded) && !decoded);
    size_t start = allocations;
    assert(opal_isolated_error_decode(bytes, size, expected, 2, NULL, &decoded));
    size_t allocation_count = allocations - start;
    size_t with_result = opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS);
    for (size_t i = 0; i < allocation_count; ++i) {
        char *failed = NULL;
        fail_at = allocations + i;
        assert(!opal_isolated_error_decode(bytes, size, expected, 2, NULL, &failed) && !failed);
        fail_at = SIZE_MAX;
        assert(opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS) == with_result);
    }
    memset(bytes, 0, size);
    assert(opal_error_is_source(decoded, "app.Startup", "Failed"));
    const OpalErrorMeta *meta = opal_error_find_meta(decoded);
    assert(opal_error_is_source(meta->cause, "app.Storage", "Failed"));
    assert(meta->suppressed_count == 1 && !strcmp(meta->suppressed[0], "Secondary"));
    assert(meta->truncation.bytes && !strcmp(meta->observed_origin, "worker é"));
    assert(strstr(meta->supervision, "Interrupted wait: here"));
    opal_string_release(decoded);
}

static void legacy_error(void) {
    uint8_t bytes[128];
    uint64_t size;
    char *decoded;
    const char *detail = "invalid digit 'b' in input";
    assert(opal_isolated_error_encode(detail, "ParseError", bytes, sizeof(bytes), &size));
    assert(!opal_isolated_error_decode(bytes, size, NULL, 0, "ParseErrors", &decoded) && !decoded);
    assert(!opal_isolated_error_decode(bytes, size, &(OpalIsolatedErrorType){NULL, detail},
        1, NULL, &decoded) && !decoded);
    assert(opal_isolated_error_decode(bytes, size, NULL, 0, "ParseError", &decoded));
    assert(!strcmp(decoded, detail));
    opal_string_release(decoded);
    bytes[size - 1] = 0;
    assert(!opal_isolated_error_decode(bytes, size, NULL, 0, "ParseError", &decoded) && !decoded);
    assert(opal_isolated_error_encode(detail, NULL, bytes, sizeof(bytes), &size));
    assert(!opal_isolated_error_decode(bytes, size, NULL, 0, "ParseError", &decoded) && !decoded);
}

static void rejected_graph(const uint8_t *bytes, uint64_t size) {
    char *decoded = NULL;
    assert(!opal_isolated_error_decode(bytes, size, &(OpalIsolatedErrorType){NULL, "E"},
        1, NULL, &decoded) && !decoded);
}

static void reject_without_rollback_allocation(const uint8_t *bytes, size_t size, size_t prefix_allocations) {
    const size_t before = opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS);
    fail_at = allocations + prefix_allocations;
    rejected_graph(bytes, size);
    assert(allocations == fail_at);
    fail_at = SIZE_MAX;
    assert(opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS) == before);
}

static void wide_error_rollback(void) {
    const uint8_t leaf[] = {0, 0, 0, 0, 0, 1, 'E'};
    enum { levels = 10, nodes = 2 + levels * OPAL_ERROR_MAX_SUPPRESSED };
    uint8_t bytes[4 + nodes * sizeof(leaf) + 1] = {0};
    memcpy(bytes + 4, leaf, sizeof(leaf));
    bytes[4] = 1;
    size_t size = 4 + sizeof(leaf);
    /* Each branch puts seven leaves before the continuing child. An
     * ordinary LIFO drop has to queue all outstanding siblings. */
    for (unsigned level = 0; level < levels; ++level) {
        for (unsigned i = 0; i < OPAL_ERROR_MAX_SUPPRESSED; ++i) {
            memcpy(bytes + size, leaf, sizeof(leaf));
            if (!i) bytes[size] = OPAL_ERROR_MAX_SUPPRESSED;
            size += sizeof(leaf);
        }
    }
    memcpy(bytes + size, leaf, sizeof(leaf));
    size += sizeof(leaf);

    char *decoded = NULL;
    const size_t start = allocations;
    assert(opal_isolated_error_decode(bytes, size, &(OpalIsolatedErrorType){NULL, "E"}, 1, NULL, &decoded));
    const size_t prefix_allocations = allocations - start;
    const size_t before_release = allocations;
    opal_string_release(decoded);
    const size_t release_allocations = allocations - before_release;
    assert(release_allocations > 0); /* Positive control: this real RC drop spills. */
    printf("async-isolated: %u-node control allocations: decode=%zu, ordinary RC drop=%zu\n",
        (unsigned)nodes, prefix_allocations, release_allocations);
    fflush(stdout);

    reject_without_rollback_allocation(bytes, size + 1, prefix_allocations); /* Trailing byte. */
    bytes[4] = 2;
    reject_without_rollback_allocation(bytes, size, prefix_allocations); /* Missing second sibling. */
}

static void supervision_requires_origin(void) {
    const uint8_t root[] = {0, 0, 0, 0, 0, 0x40, 0, 0, 0, 1, 'E', 0, 0, 0, 1, 'S'};
    const uint8_t suppressed[] = {0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 'E',
        0, 0x40, 0, 0, 0, 1, 'S', 0, 0, 0, 1, 'x'};
    rejected_graph(root, sizeof(root));
    rejected_graph(suppressed, sizeof(suppressed));
}

static void malformed_graph(void) {
    uint8_t bytes[OPAL_ERROR_MAX_BYTES + 100] = {0};
    const uint8_t leaf[] = {0, 0, 0, 0, 0, 1, 'E'};
    for (unsigned i = 0; i <= OPAL_ERROR_GRAPH_RECURSION_LIMIT + 1; ++i) {
        memcpy(bytes + 4 + i * sizeof(leaf), leaf, sizeof(leaf));
        if (i <= OPAL_ERROR_GRAPH_RECURSION_LIMIT) bytes[4 + i * sizeof(leaf)] = 1;
    }
    const size_t depth = OPAL_ERROR_GRAPH_RECURSION_LIMIT;
    rejected_graph(bytes, 4 + (depth + 2) * sizeof(leaf));
    bytes[4 + depth * sizeof(leaf)] = 0;
    char *decoded;
    assert(opal_isolated_error_decode(bytes, 4 + (depth + 1) * sizeof(leaf),
        &(OpalIsolatedErrorType){NULL, "E"}, 1, NULL, &decoded));
    opal_string_release(decoded);
    for (unsigned i = 0; i <= OPAL_ERROR_MAX_CAUSE_DEPTH + 1; ++i) {
        memcpy(bytes + 4 + i * sizeof(leaf), leaf, sizeof(leaf));
        if (i <= OPAL_ERROR_MAX_CAUSE_DEPTH) bytes[5 + i * sizeof(leaf)] = 1;
    }
    rejected_graph(bytes, 4 + (OPAL_ERROR_MAX_CAUSE_DEPTH + 2) * sizeof(leaf));
    bytes[4] = OPAL_ERROR_MAX_SUPPRESSED + 1;
    rejected_graph(bytes, 11);
    bytes[4] = 0;
    bytes[5] = 0x80;
    rejected_graph(bytes, 11);
    bytes[5] = 1;
    bytes[11] = bytes[12] = 0;
    opal_isolated_write_word(bytes + 13, OPAL_ERROR_MAX_BYTES);
    memset(bytes + 17, 'x', OPAL_ERROR_MAX_BYTES);
    rejected_graph(bytes, 17 + OPAL_ERROR_MAX_BYTES); /* Valid wire lengths, excessive owned graph. */
    rejected_graph(bytes, opal_isolated_error_limit() + 1);
}

static void stop_notes_roundtrip(void) {
    char *failure = opal_error_source("CloseFailed", "app.Cleanup");
    char *cause = opal_error_new("write failed");
    char *first = opal_error_attach_cause(failure, cause);
    char *second = opal_error_new("second cleanup");
    char *notes[] = {first, second};
    uint8_t bytes[512] = {0};
    uint64_t prefix, size;
    assert(opal_isolated_stop_notes_encode(notes, 1, 0, NULL, sizeof(bytes), &prefix));
    assert(opal_isolated_stop_notes_encode(notes, 2, 2, bytes, sizeof(bytes), &size));
    const size_t before = opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS);
    OpalIsolatedStopNotes decoded;
    const size_t start = allocations;
    assert(opal_isolated_stop_notes_decode(bytes, size, &decoded));
    const size_t decode_allocations = allocations - start;
    assert(decoded.count == 2 && decoded.omitted == 2);
    assert(opal_error_is_source(decoded.names[0], "app.Cleanup", "CloseFailed"));
    assert(!strcmp(opal_error_find_meta(decoded.names[0])->cause, "write failed"));
    assert(!strcmp(decoded.names[1], "second cleanup"));
    opal_isolated_stop_notes_drop_unpublished(&decoded);
    assert(!opal_isolated_stop_notes_decode(bytes, size - 1, &decoded) && !decoded.count);
    assert(!opal_isolated_stop_notes_decode(bytes, size + 1, &decoded) && !decoded.count);
    for (size_t i = 0; i < decode_allocations; ++i) {
        fail_at = allocations + i;
        assert(!opal_isolated_stop_notes_decode(bytes, size, &decoded) && !decoded.count);
        fail_at = SIZE_MAX;
        assert(opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS) == before);
    }

    assert(opal_isolated_stop_notes_encode(notes, 2, 2, bytes, prefix, &size) && size == prefix);
    assert(opal_isolated_stop_notes_decode(bytes, size, &decoded));
    assert(decoded.count == 1 && decoded.omitted == 3);
    opal_isolated_stop_notes_drop_unpublished(&decoded);
    assert(opal_isolated_stop_notes_encode(notes, 2, SIZE_MAX, bytes, OPAL_ISOLATED_STOP_HEADER, &size));
    assert(opal_isolated_stop_notes_decode(bytes, size, &decoded));
    assert(!decoded.count && decoded.omitted == UINT32_MAX);
    const uint8_t empty[OPAL_ISOLATED_STOP_HEADER] = {0};
    assert(!opal_isolated_stop_notes_decode(empty, sizeof(empty), &decoded));
    opal_string_release(failure);
    opal_string_release(cause);
    opal_string_release(first);
    opal_string_release(second);
}

int main(void) {
    const size_t before = opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS);
    values_roundtrip();
    values_malformed();
    value_limit_and_allocation_rollback();
    error_roundtrip();
    legacy_error();
    wide_error_rollback();
    supervision_requires_origin();
    malformed_graph();
    stop_notes_roundtrip();
    assert(opal_rc_debug_live_count_for_test(OPAL_RC_DEBUG_COUNTER_STRINGS) == before);
    return 0;
}
