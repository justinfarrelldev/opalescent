#include "runtime/opal_rc.h"
#include <assert.h>
#include <string.h>

extern char *opal_string_alloc(uint64_t);
extern void opal_string_release(char *);
#ifdef CHECK_HOST_ENTRY
#define observe_host __opalescent_entry_main
#endif
extern void observe_host(char **holder, OpalWeakRef *watch);

#ifndef CHECK_HOST_ENTRY
__attribute__((constructor))
#endif
static void observe_from_host(void) {
    char *holder = opal_string_alloc(sizeof("host"));
    assert(holder);
    memcpy(holder, "host", sizeof("host"));
    OpalWeakRef *watch = opal_weak_alloc(holder);
    assert(watch);
    observe_host(&holder, watch);
    assert(!strcmp(holder, "changed"));
    assert(!opal_weak_upgrade(watch));
    opal_weak_dec(watch);
    opal_string_release(holder);
    assert(!opal_runtime_live_heap_bytes());
}

#ifdef CHECK_HOST_ENTRY
/* Invoke the actual exported function with typed host operands instead of
 * invoking the executable's argc/argv adapter with a non-CLI signature. */
int __wrap_main(void) {
    observe_from_host();
    return 0;
}
#endif
