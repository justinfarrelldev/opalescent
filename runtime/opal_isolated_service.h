#ifndef OPAL_ISOLATED_SERVICE_H
#define OPAL_ISOLATED_SERVICE_H
#include "opal_isolated.h"

typedef struct OpalIsolatedService OpalIsolatedService;
typedef struct OpalIsolatedServiceJob OpalIsolatedServiceJob;

enum { OPAL_ISOLATED_SERVICE_POLL_MS = 5 };

/* A single scheduler owner calls this interface. Construct and drop at run
 * boundaries: they start/join dedicated threads but never launch a child.
 * workers <= jobs; all limits are positive. The path is copied and must name
 * a trusted pinned executable. The host's stdio and sole-reaper contracts
 * from opal_isolated.h apply. Unsupported hosts/images return NULL/ENOSYS
 * without creating threads or spawning. Invalid configuration and thread
 * setup failures return NULL with an OS error. */
OpalIsolatedService *opal_isolated_service_new(const char *image, size_t workers,
    size_t jobs, size_t bytes, uint32_t grace_ms, int *os_error);
void opal_isolated_service_drop(OpalIsolatedService *service); /* After all releases; NULL is a no-op. */

/* The service owns the raw storage; the caller writes the request before
 * submit and can never access it thereafter. WAIT acquires nothing; retry
 * via the scheduler. Jobs and both byte limits remain charged until release,
 * including unsubmitted and completed jobs. No language/RC values cross. */
OpalIsolatedStatus opal_isolated_service_reserve(OpalIsolatedService *service, uint32_t entry,
    size_t input_size, size_t output_limit, OpalIsolatedServiceJob **job, uint8_t **input);
void opal_isolated_service_submit(OpalIsolatedServiceJob *job); /* Once, in reservation state. */

/* Cancel works even before submit; an unclaimed job is removed without
 * launch and completes with OK/cancelled/no packet. A claimed job stays live
 * through stop/reap: cancelled success is discarded, but app errors and
 * host failure status remain observable. Cancel after publication is a no-op. */
void opal_isolated_service_cancel(OpalIsolatedServiceJob *job);

/* Poll from the owner (e.g. using bounded timer ticks while pending). Ready
 * means no worker can touch the job again and any child has been reaped.
 * The result and packet are borrowed until release. Diagnostic callbacks run
 * only within poll, receive bounded borrowed copies, and must not reenter
 * this interface. NULL discards buffered diagnostics; a full buffer drops
 * new notes. The scheduler arbitrates deadlines/inherited cancellation
 * before adopting a result. */
const OpalIsolatedOutcome *opal_isolated_service_poll(OpalIsolatedServiceJob *job,
    OpalIsolatedDiagnostic diagnostic, void *context);
void opal_isolated_service_release(OpalIsolatedServiceJob *job); /* After terminal poll. */
#endif
