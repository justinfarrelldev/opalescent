#ifndef OPAL_ASYNC_OBSERVER_H
#define OPAL_ASYNC_OBSERVER_H
#include <inttypes.h>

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
