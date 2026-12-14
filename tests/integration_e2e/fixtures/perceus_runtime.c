/* Run with -DOPAL_ENABLE_INTERNAL_TESTING, linked against the production runtime. */
#include "opal_rc.h"
#include "opal_test_alloc.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
extern char *opal_string_adopt(char *);
typedef struct { void *value; const char *error; } PointerResult;
extern PointerResult bytes_from_hex(const char *);

extern char *opal_string_alloc(uint64_t);
extern char *opal_string_retain(char *);
extern void opal_string_release(char *);
typedef struct { char *value; const char *error; } Finish;
typedef struct OpalStringBuilder OpalStringBuilder;
extern OpalStringBuilder *string_builder_new(void);
extern PointerResult string_builder_push(OpalStringBuilder *, const char *);
extern Finish string_builder_finish(OpalStringBuilder *);

static void leaf(void) {
    void *value = opal_rc_alloc(8, NULL);
    assert(value);
    opal_test_fail_next_allocation_for_test();
    opal_rc_dec(value);
    assert(!opal_rc_alloc(8, NULL)); /* dropping did not consume the injected failure */
}

static void strings(void) {
    char *literal = "literal";
    opal_string_release(opal_string_retain(literal));
    char *raw = strdup(literal);
    opal_rc_debug_note_alloc(OPAL_RC_DEBUG_COUNTER_STRINGS);
    char *adopted = opal_string_adopt(raw);
    assert(!strcmp(adopted, literal));
    opal_string_release(adopted);
    char *values[8192];
    for (size_t i = 0; i < 8192; i++) {
        values[i] = opal_string_alloc(16);
        assert(values[i]);
        snprintf(values[i], 16, "%zu", i);
    }
    for (size_t i = 0; i < 8192; i++) {
        char *alias = opal_string_retain(values[i]);
        opal_string_release(values[i]);
        assert(alias[0]);
        opal_string_release(alias);
    }
    assert(opal_runtime_live_heap_bytes() == 0);
}

static void builder(void) {
    OpalStringBuilder *b = string_builder_new();
    opal_test_fail_next_allocation_for_test();
    PointerResult push = string_builder_push(b, "hello");
    assert(push.error && !strcmp(push.error, "AllocationFailureError"));
    assert(!string_builder_push(b, "hello").error);
    opal_test_fail_next_allocation_for_test();
    Finish failed = string_builder_finish(b);
    assert(!failed.value && failed.error && !strcmp(failed.error, "AllocationFailureError"));
    Finish retry = string_builder_finish(b);
    assert(retry.value && !retry.error && !strcmp(retry.value, "hello"));
    opal_string_release(retry.value);
    opal_rc_dec(b);
    assert(opal_runtime_live_heap_bytes() == 0);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    if (!strcmp(argv[1], "leaf")) leaf();
    else if (!strcmp(argv[1], "strings")) strings();
    else if (!strcmp(argv[1], "builder")) builder();
    else if (!strcmp(argv[1], "invalid-history")) {
        opal_rc_debug_note_free(OPAL_RC_DEBUG_COUNTER_BYTES);
    } else if (!strcmp(argv[1], "leak-control")) {
        /* Multiple lost owners avoid a conservative last-register root. */
        for (size_t i = 0; i < 16; i++) (void)opal_rc_alloc(73, NULL);
    } else if (!strcmp(argv[1], "bytes-oom")) {
        opal_test_fail_next_allocation_for_test();
        (void)bytes_from_hex("ff");
    } else return 2;
    return 0;
}
