#ifndef OPAL_ISOLATED_H
#define OPAL_ISOLATED_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Owner-thread supervisor for one pinned image per operation. No managed
 * values, executable names from Opalescent, or inherited handles cross it. */
typedef struct OpalIsolatedPool OpalIsolatedPool;
typedef struct OpalIsolated OpalIsolated;
typedef struct OpalIsolatedChild OpalIsolatedChild;

enum { OPAL_ISOLATED_PACKET_LIMIT = 16 * 1024 * 1024, OPAL_ISOLATED_DIAGNOSTIC_LIMIT = 1024 };

typedef enum {
    OPAL_ISOLATED_OK,
    OPAL_ISOLATED_WAIT,
    OPAL_ISOLATED_LAUNCH_FAILURE,
    OPAL_ISOLATED_TRANSFER_FAILURE,
    OPAL_ISOLATED_COMMUNICATION_FAILURE,
    OPAL_ISOLATED_UNEXPECTED_EXIT,
} OpalIsolatedStatus;

typedef enum {
    OPAL_ISOLATED_NO_PACKET = 0,
    OPAL_ISOLATED_SUCCESS = 1,
    OPAL_ISOLATED_APPLICATION_ERROR = 2,
    /* A stopped reply exposes a packet only when it carries cleanup notes. */
    OPAL_ISOLATED_STOPPED = 4,
} OpalIsolatedPacketKind;

typedef struct {
    OpalIsolatedStatus status;
    OpalIsolatedPacketKind kind;
    const uint8_t *bytes;
    size_t size;
    int os_error;
    int exit_code;
    int signal;
    bool cancelled;
    bool terminated;
    bool unknown_outcome;
} OpalIsolatedOutcome;

typedef void (*OpalIsolatedDiagnostic)(void *context, const uint8_t *bytes, size_t size);

/* All limits must be positive. WAIT acquires nothing: the scheduler owns
 * asynchronous admission order and removes cancelled waiters. A reservation
 * stays charged for both packet bounds until the owner releases it. */
OpalIsolatedPool *opal_isolated_pool_new(size_t jobs, size_t bytes, uint32_t grace_ms);
void opal_isolated_pool_drop(OpalIsolatedPool *pool);
OpalIsolatedStatus opal_isolated_reserve(OpalIsolatedPool *pool, uint32_t entry, size_t input_size,
                                       size_t output_limit, OpalIsolated **operation, uint8_t **input);

/* Call exactly once on a launch service after filling the reserved input.
 * Cancel before the launch CAS prevents spawning. A stop latched during
 * launch is sent by the owner after publication, starting grace. The service
 * must wake the owner after publication. Keep the operation alive until the
 * callback returns (or disarm it); use a trusted, pinned image at an absolute
 * path. The Linux host must keep fds 0, 1 and 2 occupied throughout launch,
 * including concurrent launches. From before launch until all children are
 * reaped, keep SIGCHLD at SIG_DFL without SA_NOCLDWAIT and leave all waits for
 * these children to the supervisor (no overlapping wait-any). Numeric-PID
 * signaling relies on these invariants; point-in-time checks cannot enforce them. */
void opal_isolated_launch(OpalIsolated *operation, const char *image);
void opal_isolated_cancel(OpalIsolated *operation, uint64_t now_ms);

/* Bounded, nonblocking owner turn. Use the same monotonic clock for step
 * and cancel. Completion waits for exit/reap and IPC quiescence. The owner
 * arbitrates timeout and inherited cancellation before adopting any result,
 * and records a genuine late status or APPLICATION_ERROR without adopting a
 * cancelled success. Route through the parent's nonblocking diagnostic
 * coordinator; do not retain bytes or forward them across ownership transitions. */
bool opal_isolated_step(OpalIsolated *operation, uint64_t now_ms,
                        OpalIsolatedDiagnostic diagnostic, void *context);
/* NULL while pending; outcome and its raw packet are borrowed until release. */
const OpalIsolatedOutcome *opal_isolated_outcome(const OpalIsolated *operation);
void opal_isolated_release(OpalIsolated *operation);

/* Optional readiness hints between steps. Negative fds have no interest.
 * The owner must also schedule a bounded poll tick while a child is live to
 * notice exit and grace expiry even if no fd is ready. Never retain a watch
 * across a step or release without disarming it or checking its generation. */
typedef struct { int data, diagnostics; bool want_write; } OpalIsolatedInterest;
OpalIsolatedInterest opal_isolated_interest(const OpalIsolated *operation);

/* Generated startup checks this before normal runtime initialization. The
 * entry callback owns child-local decoding/execution; return without a reply
 * only when cooperatively stopped. One synchronous reply copies raw bytes
 * into IPC. Oversize results send a typed transfer failure. */
bool opal_isolated_child_requested(int argc, char *const argv[]);
typedef void (*OpalIsolatedDispatch)(OpalIsolatedChild *child, uint32_t entry,
                                    const uint8_t *bytes, size_t size);
int opal_isolated_child_main(OpalIsolatedDispatch dispatch);
bool opal_isolated_child_stopping(const OpalIsolatedChild *child);
bool opal_isolated_child_reply(OpalIsolatedChild *child, OpalIsolatedPacketKind kind,
                               const uint8_t *bytes, size_t size);
bool opal_isolated_child_transfer_failure(OpalIsolatedChild *child);
bool opal_isolated_child_diagnostic(const OpalIsolatedChild *child, const uint8_t *bytes, size_t size);

#endif
