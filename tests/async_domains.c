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
