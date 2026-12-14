/* Measure generated calls, not the runtime's internal worklist operations. */
#include "opal_rc.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

int __real_main(int, char **);
int __real_opal_rc_is_reuse_eligible(const void *);
void __real_opal_rc_inc(void *);
void __real_opal_rc_dec(void *);
static int baseline;
static size_t retains, releases;

int __wrap_opal_rc_is_reuse_eligible(const void *value) {
    return !baseline && __real_opal_rc_is_reuse_eligible(value);
}
void __wrap_opal_rc_inc(void *value) {
    if (value) ++retains;
    __real_opal_rc_inc(value);
}
void __wrap_opal_rc_dec(void *value) {
    if (value) ++releases;
    __real_opal_rc_dec(value);
}
int __wrap_main(int argc, char **argv) {
    const char *mode = getenv("OPAL_BENCH_MODE");
    assert(mode);
    baseline = !strcmp(mode, "baseline");
    clock_t start = clock();
    int status = __real_main(argc, argv);
    double seconds = (double)(clock() - start) / CLOCKS_PER_SEC;
    size_t arrays = opal_rc_debug_alloc_count_for_test(OPAL_RC_DEBUG_COUNTER_ARRAYS);
    fprintf(stderr, "%s arrays=%zu reuse=%zu retains=%zu releases=%zu peak_rc_bytes=%zu cpu_s=%.3f\n",
            mode, arrays, opal_rc_reuse_count_for_test(), retains, releases,
            opal_runtime_peak_heap_bytes(), seconds);
    assert(arrays == (baseline ? 1000001 : 1));
    assert(opal_rc_reuse_count_for_test() == (baseline ? 0 : 1000000));
    assert(!opal_runtime_live_heap_bytes());
    return status;
}
