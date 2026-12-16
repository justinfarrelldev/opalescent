/* Linked only into generated Linux fixture executables. An immortal registry
 * can mask leaks from LSan, so also require balance in every Perceus class. */
/* Included at the end of the embedded runtime translation unit. */
#include <stdio.h>
#include <stdlib.h>

__attribute__((destructor)) static void check_owners(void) {
    int failed = 0;
    for (int i = 0; i < OPAL_RC_DEBUG_COUNTER_KIND_COUNT; ++i) {
        size_t live = opal_rc_debug_counters[i].live_count;
        size_t allocs = opal_rc_debug_counters[i].alloc_count;
        size_t frees = opal_rc_debug_counters[i].free_count;
        if (live || allocs != frees) {
            fprintf(stderr, "RC kind %d: allocated=%zu freed=%zu live=%zu\n", i, allocs, frees, live);
            failed = 1;
        }
    }
    if (failed) abort();
    const char *marker = getenv("OPAL_NATIVE_BALANCE");
    if (marker) {
        FILE *log = fopen(marker, "a");
        if (!log || fputs("balanced\n", log) < 0 || fclose(log)) abort();
    }
    fputs("async RC audit passed\n", stderr);
}
