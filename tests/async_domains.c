/* The worker sees an empty registry even while the submitter owns weak
 * observers, module roots, error metadata and a pending allocation fault.
 * No managed pointer crosses the boundary, even in this test. */
#define _GNU_SOURCE
#define OPAL_ENABLE_INTERNAL_TESTING 1
#include <assert.h>
#include "../runtime/opal_async_worker.h"
#include "../runtime/opal_rc.c"
#include "../runtime/opal_string.c"
#include "../runtime/opal_error.c"

#include "../runtime/opal_transfer_error.h"

static char *with_meta(const char *name) {
    char *value = opal_error_duplicate_text(name);
    assert(value && opal_error_alloc_meta(value));
    return value;
}

static OPAL_WORKER_ENTRY export_failure(void *output) {
    char *value = with_meta("Rejected");
    OpalErrorMeta *meta = opal_error_find_meta(value);
    meta->family = strdup("src/provider.types.op::Decision");
    meta->cause = with_meta("cause");
    meta->supervision = strdup("supervisor");
    meta->observed_origin = strdup("worker.op:7");
    meta->truncation.bytes = 1;
    char *nested = with_meta("rename");
    opal_error_suppress_owned(nested, with_meta("unlink"));
    opal_error_suppress_owned(value, nested);
    opal_error_suppress_owned(value, with_meta("close"));
    assert(opal_transfer_error_export(output, value));
    opal_string_release(value);
    assert(!registered_string_count && !opal_runtime_live_heap_bytes());
    return 0;
}

static void import_failure(void) {
    OpalTransferError packet = {0};
    OpalWorker producer;
    opal_worker_start(&producer, export_failure, &packet);
    opal_worker_join(&producer);
    assert(packet.length && !registered_string_count);
    /* Import rollback at every partial field, including after cause and
     * nested suppression shares have already been installed. */
    size_t length = packet.length;
    for (packet.length = 0; packet.length < length; ++packet.length) {
        assert(!opal_transfer_error_import(&packet));
        assert(!registered_string_count && !opal_runtime_live_heap_bytes());
    }
    char *received = opal_transfer_error_import(&packet);
    opal_transfer_error_drop(&packet);
    assert(received && !strcmp(received, "Rejected"));
    OpalErrorMeta *meta = opal_error_find_meta(received);
    assert(meta && !strcmp(meta->cause, "cause") && !strcmp(meta->family, "src/provider.types.op::Decision"));
    assert(!strcmp(meta->observed_origin, "worker.op:7") && !strcmp(meta->supervision, "supervisor"));
    assert(meta->truncation.bytes && meta->suppressed_count == 2);
    assert(!strcmp(meta->suppressed[0], "rename") && !strcmp(meta->suppressed[1], "close"));
    assert(!strcmp(opal_error_find_meta(meta->suppressed[0])->suppressed[0], "unlink"));
    opal_string_release(received);
    assert(!registered_string_count && !opal_runtime_live_heap_bytes());
}

static void reject_incomplete_graphs(void) {
    OpalTransferError packet = {0};
    char *root = with_meta("root");
    OpalErrorMeta *tail = opal_error_find_meta(root);
    for (unsigned i = 0; i < OPAL_ERROR_MAX_CAUSE_DEPTH; ++i) {
        tail->cause = with_meta("cause");
        tail = opal_error_find_meta(tail->cause);
    }
    assert(opal_transfer_error_export(&packet, root));
    char *copy = opal_transfer_error_import(&packet);
    assert(copy && copy != root && opal_error_cause_depth(copy, 0) == OPAL_ERROR_MAX_CAUSE_DEPTH);
    opal_string_release(copy);
    opal_transfer_error_drop(&packet);
    tail->cause = with_meta("too deep");
    assert(!opal_transfer_error_export(&packet, root));
    assert(!packet.bytes && !packet.length && !packet.capacity);
    opal_string_release(root);
    assert(!registered_string_count && !opal_runtime_live_heap_bytes());
}

/* A successful public attachment must remain exportable when it becomes
 * the child of another freshly allocated error. */
static void deep_suppression(void) {
    OpalTransferError packet = {0};
    char *chain = with_meta("leaf");
    for (unsigned i = 0; i < OPAL_ERROR_GRAPH_RECURSION_LIMIT; ++i) {
        char *parent = with_meta("parent");
        opal_error_suppress_owned(parent, chain);
        assert(error_suppressed_length(parent) == 1);
        chain = parent;
    }
    assert(opal_transfer_error_export(&packet, chain));
    opal_transfer_error_drop(&packet);
    char *cause = opal_error_attach_cause("wrapper", chain);
    char *prior = opal_error_attach_cause("wrapper", "first");
    char *fallback = opal_error_attach_cause(prior, chain);
    assert(!error_suppressed_length(fallback) && opal_error_find_meta(fallback)->truncation.suppressed_count);
    assert(!strcmp(opal_error_find_meta(fallback)->cause, "first"));
    assert(!opal_error_find_meta(prior)->truncation.suppressed_count);
    opal_string_release(prior);
    opal_string_release(fallback);
    char *outer = with_meta("outer");
    opal_error_suppress_owned(outer, chain);
    assert(opal_transfer_error_export(&packet, outer));
    assert(!error_suppressed_length(outer) && opal_error_find_meta(outer)->truncation.suppressed_count);
    opal_transfer_error_drop(&packet);
    assert(opal_transfer_error_export(&packet, cause));
    assert(!opal_error_find_meta(cause)->cause && opal_error_find_meta(cause)->truncation.cause_depth);
    opal_transfer_error_drop(&packet);
    opal_string_release(cause);
    opal_string_release(outer);
    assert(!registered_string_count && !opal_runtime_live_heap_bytes());
}

/* The attachment budget is not an identity or wire-size limit. A primary
 * may be larger, and a later observation adds context after attachment. */
static void large_identity(void) {
    char *text = malloc(OPAL_ERROR_IDENTITY_BYTES);
    assert(text);
    memset(text, 'x', OPAL_ERROR_IDENTITY_BYTES - 1);
    text[OPAL_ERROR_IDENTITY_BYTES - 1] = 0;
    char *source = opal_error_source(text, text);
    opal_error_suppress_owned(source, with_meta("excess"));
    OpalTransferError packet = {0};
    assert(opal_transfer_error_export(&packet, source));
    opal_string_release(source);
    char *copy = opal_transfer_error_import(&packet);
    opal_transfer_error_drop(&packet);
    assert(copy && opal_error_is_source(copy, text, text));
    assert(strlen(copy) == OPAL_ERROR_IDENTITY_BYTES - 1);
    assert(opal_error_find_meta(copy)->truncation.bytes && !error_suppressed_length(copy));
    opal_string_release(copy);

    text[OPAL_ERROR_MAX_BYTES - 2 * sizeof(OpalErrorMeta) - 6] = 0;
    source = opal_error_attach_cause("root", text);
    assert(opal_error_find_meta(source)->cause);
    char site[449];
    memset(site, 's', sizeof(site) - 1);
    site[448] = 0;
    source = opal_error_supervised(source, site, site, site);
    assert(opal_transfer_error_export(&packet, source));
    assert(packet.length > OPAL_ERROR_MAX_BYTES);
    opal_string_release(source);
    copy = opal_transfer_error_import(&packet);
    opal_transfer_error_drop(&packet);
    assert(copy && !strcmp(opal_error_find_meta(copy)->cause, text));
    assert(!strcmp(opal_error_find_meta(copy)->observed_origin, site));
    assert(strstr(opal_error_find_meta(copy)->supervision, site));
    opal_string_release(copy);
    free(text);
    assert(!registered_string_count && !opal_runtime_live_heap_bytes());
}

static char *local_error(void) {
    char *error = opal_error_duplicate_text("LocalError");
    assert(error && opal_error_alloc_meta(error));
    opal_rc_register_module_root(error);
    return error;
}

static OPAL_WORKER_ENTRY domain(void *unused) {
    (void)unused;
    assert(!opal_runtime_live_heap_bytes() && !opal_runtime_peak_heap_bytes());
    assert(!registered_string_count && !dynamic_observers && !module_roots);
    assert(!opal_test_fail_next_allocation && !opal_test_reuse_count);
    assert(!opal_rc_debug_alloc_count_for_test(OPAL_RC_DEBUG_COUNTER_WEAK_HANDLES));
    for (unsigned i = 0; i < 1000; ++i) {
        char *error = local_error();
        OpalWeakRef *observer = opal_weak_alloc(error);
        assert(opal_error_find_meta(error) && registered_string_count == 1);
        assert(dynamic_observers == 1 && opal_runtime_live_heap_bytes());
        opal_rc_release_domain_roots();
        assert(!opal_weak_upgrade(observer) && !registered_string_count);
        opal_weak_dec(observer);
        assert(!dynamic_observers && !module_roots && !opal_runtime_live_heap_bytes());
    }
    assert(opal_rc_debug_free_count_for_test(OPAL_RC_DEBUG_COUNTER_WEAK_HANDLES) == 1000);
    return 0;
}

int main(void) {
    import_failure();
    reject_incomplete_graphs();
    deep_suppression();
    large_identity();
    char *original = local_error();
    OpalWeakRef *observer = opal_weak_alloc(original);
    size_t live = opal_runtime_live_heap_bytes();
    uint64_t generation = opal_std_root_generation;
    opal_test_fail_next_allocation_for_test();
    OpalWorker workers[2];
    for (unsigned i = 0; i < 2; ++i) opal_worker_start(&workers[i], domain, NULL);
    for (unsigned i = 0; i < 2; ++i) opal_worker_join(&workers[i]);
    assert(opal_test_fail_next_allocation && opal_std_root_generation == generation);
    opal_test_reset_allocation_failure_for_test();
    assert(opal_runtime_live_heap_bytes() == live && dynamic_observers == 1);
    assert(opal_rc_debug_alloc_count_for_test(OPAL_RC_DEBUG_COUNTER_WEAK_HANDLES) == 1);
    assert(registered_string_count == 1 && opal_error_find_meta(original));
    /* The low-level upgrade is a borrow; only the module root owns it. */
    assert(opal_weak_upgrade(observer) == original);
    assert(opal_rc_strong_count_for_test(original) == 1);
    opal_rc_release_module_roots();
    assert(!opal_weak_upgrade(observer) && opal_std_root_generation == generation + 1);
    opal_weak_dec(observer);
    assert(!dynamic_observers && !registered_string_count && !opal_runtime_live_heap_bytes());
    return 0;
}
