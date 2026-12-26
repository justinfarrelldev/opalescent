#ifndef OPAL_ASYNC_OBSERVER_H
#define OPAL_ASYNC_OBSERVER_H
#include <inttypes.h>
#include <stddef.h>

/* Host-owned single-writer/single-reader mailbox. Attach and detach on the
 * executor thread outside a run. One independent reader supplies a buffer
 * of at least OPAL_WATCHDOG_BYTES bytes. A repeated read returns zero and
 * prefixes the last snapshot with [stale]. Join it before freeing the box.
 * No callback into the application or retained managed state is involved. */
enum { OPAL_WATCHDOG_BYTES = 32768 + 16 };
typedef struct OpalAsyncWatchdog OpalAsyncWatchdog;
OpalAsyncWatchdog *opal_async_watchdog_new(void);
void opal_async_set_watchdog(OpalAsyncWatchdog *watch);
int opal_async_watchdog_read(OpalAsyncWatchdog *watch, char *text, size_t capacity);
void opal_async_watchdog_free(OpalAsyncWatchdog *watch);

#define OPAL_SLOW_TURN_MESSAGE \
    "async worker ran for %" PRId64 " ms without suspension; " \
    "split work and await yield_now() between chunks"

/* Owner-thread hook. Report once after a slow root drains, never inside a
 * scheduler turn. The caller owns the context and must unregister it. */
typedef void (*OpalTurnObserver)(uint64_t count, int64_t longest_ms, void *context);
void opal_async_set_turn_observer(OpalTurnObserver observer, void *context);

/* An inconsistent ownership graph is fatal. The isolated test worker may
 * report the invariant violation before termination, never resume the task. */
typedef void (*OpalLeakObserver)(const char *kind, uint64_t owner, const char *site, void *context);
void opal_std_async_set_leak_observer(OpalLeakObserver observer, void *context);
#endif
