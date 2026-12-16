/* One owned share enters the accumulator for each actual failure. A
 * published error held by somebody else must never gain our attachments. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_error.c"

static int reported;
static void report(const char *failure) {
    if (!reported) {
        assert(!strcmp(failure, "Nested"));
        assert(error_suppressed_length(failure) == 1);
    } else {
        assert(reported == 1 && !strcmp(failure, "Sibling"));
    }
    ++reported;
}

int main(void) {
    char *nested = opal_error_new("Nested");
    opal_error_record_cleanup(&nested, opal_error_new("Descendant"));
    char *scope = NULL;
    opal_error_record_cleanup(&scope, nested);
    opal_error_record_cleanup(&scope, opal_error_new("Sibling"));
    opal_error_report_cleanup(scope, report);
    assert(reported == 2 && error_suppressed_length(scope) == 2);
    opal_string_release(scope);
    char *outgoing = NULL;
    opal_error_record_cleanup(&outgoing, NULL);
    assert(!outgoing);
    opal_error_record_cleanup(&outgoing, opal_error_new("First"));
    char *alias = opal_string_retain(outgoing);
    opal_error_record_cleanup(&outgoing, opal_error_new("Second"));
    opal_error_record_cleanup(&outgoing, "Static");
    assert(!strcmp(outgoing, "First") && outgoing != alias);
    assert(!error_suppressed_length(alias));
    assert(error_suppressed_length(outgoing) == 2);
    FsStringResult second = error_suppressed_at(outgoing, 0);
    FsStringResult third = error_suppressed_at(outgoing, 1);
    assert(!second.error && !strcmp(second.value, "Second"));
    assert(!third.error && !strcmp(third.value, "Static"));
    for (int i = 0; i < 100; ++i)
        opal_error_record_cleanup(&outgoing, opal_error_new("Additional"));
    assert(error_suppressed_length(outgoing) == OPAL_ERROR_MAX_SUPPRESSED);
    assert(opal_error_find_meta(outgoing)->truncation.suppressed_count);
    opal_string_release(outgoing);
    opal_string_release(second.value);
    opal_string_release(third.value);
    opal_string_release(alias);
    assert(!opal_runtime_live_heap_bytes());
}
