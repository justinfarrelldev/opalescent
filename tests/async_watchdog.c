/* Only linked into the intentionally stalled service-loop fixture. The
 * scheduler cannot help this reader: it is inside a non-yielding cleanup. */
#include <assert.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include "opal_async_observer.h"

static OpalAsyncWatchdog *watch;
static pthread_t reader;

static void *observe_progress(void *unused) {
    (void)unused;
    char text[OPAL_WATCHDOG_BYTES];
    for (;;) {
        char signal;
        if (read(STDIN_FILENO, &signal, 1) != 1) break;
        int fresh = opal_async_watchdog_read(watch, text, sizeof(text));
        assert(fresh == (signal == 'F'));
        assert(strstr(text, "Task ") && strstr(text, "progress=") && strstr(text, " running"));
        assert(strstr(text, "main.op:") && strstr(text, "await compute"));
        assert(!strstr(text, "input 42") && !strstr(text, "held "));
        assert(!!strstr(text, "[stale]") == !fresh);
        dprintf(STDERR_FILENO, "watchdog %s: %.32s\n", fresh ? "progress" : "unchanged", text);
    }
    return NULL;
}

__attribute__((constructor)) static void attach(void) {
    watch = opal_async_watchdog_new();
    assert(watch);
    opal_async_set_watchdog(watch);
    assert(!pthread_create(&reader, NULL, observe_progress, NULL));
}

__attribute__((destructor)) static void detach(void) {
    opal_async_set_watchdog(NULL);
    assert(!pthread_join(reader, NULL));
    opal_async_watchdog_free(watch);
}
