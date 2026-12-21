#ifndef OPAL_CANCELLATION_H
#define OPAL_CANCELLATION_H

#include "opal_portability.h"
#include <stdint.h>
#if !OPAL_WINDOWS
#include <stdatomic.h>
#endif

/* Only the sticky bit crosses threads. The owning scheduler must keep the
 * token (and thus its immutable generation) alive until observers quiesce.
 * Retain/release are still local Perceus operations, never worker calls. */
typedef struct OpalCancellationSource {
  uint64_t generation;
#if OPAL_WINDOWS
  volatile LONG requested;
#else
  atomic_int requested;
#endif
} OpalCancellationSource;

typedef struct OpalCancellationToken {
  OpalCancellationSource *source;
  uint64_t generation;
} OpalCancellationToken;

static inline int opal_token_requested(const OpalCancellationToken *token) {
  if (!token || !token->source || token->generation != token->source->generation) return 0;
#if OPAL_WINDOWS
  return InterlockedCompareExchange(&token->source->requested, 0, 0) != 0;
#else
  return atomic_load_explicit(&token->source->requested, memory_order_acquire);
#endif
}

#endif
