/* One owned share enters the accumulator for each actual failure. A
 * published error held by somebody else must never gain our attachments. */
#define _GNU_SOURCE
#include <assert.h>
#include "../runtime/opal_error.c"
#include "../runtime/opal_async.c"

static void admission_order_at_capacity(void) {
    OpalAsyncTask owner = {0};
    opal_current_task = &owner;
    for (unsigned i = OPAL_ERROR_MAX_SUPPRESSED + 3; i; --i) {
        owner.reporting = i;
        opal_async_suppress(i == 1 ? "earliest" : "other");
        assert(owner.suppressed->children == owner.suppressed->count);
    }
    assert(owner.suppressed->omitted == 3);
    assert(!strcmp(owner.suppressed->names[0], "earliest"));
    for (size_t i = 0; i < OPAL_ERROR_MAX_SUPPRESSED; ++i)
        assert(owner.suppressed->order[i] == i + 1);
    opal_async_drop_notes(&owner);
    assert(!opal_runtime_live_heap_bytes());
    opal_current_task = NULL;
}

static void child_priority_at_capacity(void) {
    OpalAsyncTask owner = {0};
    opal_current_task = &owner;
    for (int i = 0; i < OPAL_ERROR_MAX_SUPPRESSED; ++i)
        opal_async_suppress_cleanup(i ? "later" : "first");
    opal_async_suppress("child-a");
    opal_async_suppress("child-b");
    opal_async_suppress_cleanup("discarded");
    assert(owner.suppressed->omitted == 3);
    char *primary = opal_async_finish_error(opal_error_new("timeout"));
    const OpalErrorMeta *meta = opal_error_find_meta(primary);
    assert(meta->truncation.suppressed_count && meta->suppressed_count == OPAL_ERROR_MAX_SUPPRESSED);
    assert(!strcmp(meta->suppressed[0], "child-a"));
    assert(!strcmp(meta->suppressed[1], "child-b"));
    assert(!strcmp(meta->suppressed[2], "first"));
    assert(!owner.suppressed);
    opal_string_release(primary);
    opal_current_task = NULL;
}

/* Exercise all three exits from a full suspended accumulator: propagated,
 * cancelled, and displaced by an assertion before a decision. */
static void pending_capacity(void) {
    for (int mode = 0; mode < 3; ++mode) {
        char *slot = NULL;
        opal_error_stage_cleanup(&slot, opal_error_new("First"));
        for (int i = 0; i < OPAL_ERROR_MAX_SUPPRESSED + 3; ++i)
            opal_error_stage_cleanup(&slot, opal_error_new("Later"));
        assert(!error_suppressed_length(slot));
        if (mode == 0) {
            opal_error_commit_cleanup(slot);
            assert(error_suppressed_length(slot) == OPAL_ERROR_MAX_SUPPRESSED);
            assert(opal_error_find_meta(slot)->truncation.suppressed_count);
        } else if (mode == 1) {
            OpalAsyncTask owner = {0};
            opal_current_task = &owner;
            opal_async_cancel_cleanup(slot);
            assert(owner.suppressed->omitted == 4);
            slot = opal_async_finish_error(opal_error_new("Timeout"));
            assert(opal_error_find_meta(slot)->truncation.suppressed_count);
            opal_current_task = NULL;
        }
        opal_string_release(slot);
        assert(!opal_runtime_live_heap_bytes());
    }
}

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

/* A using adapter can return a static identity. A later deferred
 * failure must never treat its literal storage as mutable metadata. */
static void mixed_cleanup(void (*record)(char **, char *)) {
    char *mixed = NULL;
    record(&mixed, "TerminalSessionRestoreError");
    record(&mixed, NULL);
    record(&mixed, opal_error_new("Later"));
    opal_error_commit_cleanup(mixed);
    assert(!strcmp(mixed, "TerminalSessionRestoreError"));
    assert(error_suppressed_length(mixed) == 1);
    assert(!strcmp(opal_error_find_meta(mixed)->suppressed[0], "Later"));
    opal_string_release(mixed);
    assert(!opal_runtime_live_heap_bytes());
}

static void bounded_failure_sites(void) {
    char site[456];
    for (size_t length = 445; length <= 448; ++length) {
        memset(site, 'a', length);
        strcpy(site + length, "\xf0\x9f\x8c\xa7");
        char *observed = opal_std_error_observed(opal_error_new("failure"), site);
        assert(strlen(opal_error_find_meta(observed)->observed_origin) == length);
        char *reported = opal_error_supervised(observed, "relay", site, site);
        const char *context = opal_std_error_supervision_context(reported);
        assert(context && !strchr(context, 0xf0) && !strstr(context, "relay"));
        opal_string_release(reported);
        assert(!opal_runtime_live_heap_bytes());
    }
}

int main(void) {
    bounded_failure_sites();
    mixed_cleanup(opal_error_record_cleanup);
    mixed_cleanup(opal_error_stage_cleanup);
    char *nested = opal_error_new("Nested");
    opal_error_record_cleanup(&nested, opal_error_new("Descendant"));
    char *scope = NULL;
    opal_error_stage_cleanup(&scope, nested);
    opal_error_stage_cleanup(&scope, opal_error_new("Sibling"));
    assert(!opal_error_report_cleanup(scope, report));
    assert(error_suppressed_length(scope) == 1);
    opal_error_commit_cleanup(scope);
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
    admission_order_at_capacity();
    child_priority_at_capacity();
    pending_capacity();
    assert(!opal_runtime_live_heap_bytes());
}
