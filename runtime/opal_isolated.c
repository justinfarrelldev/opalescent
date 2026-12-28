#define _GNU_SOURCE 1
#include "opal_isolated.h"
#include "opal_isolated_posix.h"
#include "opal_isolated_wire.h"
#include <errno.h>
#include <stdatomic.h>
#include <stdlib.h>

struct OpalIsolatedPool { size_t slots, capacity, jobs, bytes; uint32_t grace_ms; };

typedef enum { ISOLATED_QUEUED, ISOLATED_LAUNCHING, ISOLATED_PUBLISHED, ISOLATED_SKIPPED } OpalIsolatedLaunch;
#if OPAL_ISOLATED_POSIX
typedef enum {
    ISOLATED_REPLY_UNCONFIRMED,
    ISOLATED_REPLY_FRAMED,
    ISOLATED_REPLY_INCOMPLETE_EOF,
    ISOLATED_REPLY_MALFORMED,
} OpalIsolatedReplyState;
#endif
struct OpalIsolated {
    OpalIsolatedPool *pool;
    size_t input_size, output_limit;
    atomic_int launch;
    int launch_error;
    bool done;
    OpalIsolatedOutcome outcome;
#if OPAL_ISOLATED_POSIX
    OpalIsolatedProcess process;
    bool stopping, kill_sent;
    uint64_t stop_started;
    int stream_error;
    OpalIsolatedReplyState reply_state;
    size_t sent, header_received, received, output_size;
    uint32_t reply_tag;
    uint8_t reply_header[OPAL_ISOLATED_HEADER_SIZE];
    uint8_t *output;
#endif
    uint8_t request[];
};

OpalIsolatedPool *opal_isolated_pool_new(size_t jobs, size_t bytes, uint32_t grace_ms) {
    if (!jobs || !bytes || !grace_ms) abort();
    OpalIsolatedPool *pool = malloc(sizeof(*pool));
    if (!pool) abort();
    *pool = (OpalIsolatedPool){.slots = jobs, .capacity = bytes, .grace_ms = grace_ms};
    return pool;
}

void opal_isolated_pool_drop(OpalIsolatedPool *pool) {
    if (pool->jobs || pool->bytes) abort();
    free(pool);
}

OpalIsolatedStatus opal_isolated_reserve(OpalIsolatedPool *pool, uint32_t entry, size_t input_size,
                                       size_t output_limit, OpalIsolated **operation, uint8_t **input) {
    *operation = NULL;
    *input = NULL;
    if (!entry || input_size > OPAL_ISOLATED_PACKET_LIMIT || output_limit > OPAL_ISOLATED_PACKET_LIMIT ||
        input_size + output_limit > pool->capacity) return OPAL_ISOLATED_TRANSFER_FAILURE;
    size_t bytes = input_size + output_limit;
    if (pool->jobs == pool->slots || bytes > pool->capacity - pool->bytes) return OPAL_ISOLATED_WAIT;
    pool->jobs++;
    pool->bytes += bytes;
    OpalIsolated *job = calloc(1, sizeof(*job) + OPAL_ISOLATED_HEADER_SIZE + input_size);
    if (!job) abort();
    job->pool = pool;
    job->input_size = input_size;
    job->output_limit = output_limit;
    atomic_init(&job->launch, ISOLATED_QUEUED);
    opal_isolated_header(job->request, entry, (uint32_t)input_size, (uint32_t)output_limit);
    *input = job->request + OPAL_ISOLATED_HEADER_SIZE;
    *operation = job;
    return OPAL_ISOLATED_OK;
}

void opal_isolated_launch(OpalIsolated *job, const char *image) {
    int expected = ISOLATED_QUEUED;
    if (!atomic_compare_exchange_strong(&job->launch, &expected, ISOLATED_LAUNCHING)) {
        if (expected != ISOLATED_SKIPPED) abort();
        return;
    }
#if OPAL_ISOLATED_POSIX
    job->launch_error = opal_isolated_spawn(&job->process, image);
#else
    (void)image;
    job->launch_error = ENOSYS;
#endif
    atomic_store_explicit(&job->launch, ISOLATED_PUBLISHED, memory_order_release);
}

#if OPAL_ISOLATED_POSIX
static void opal_isolated_stop(OpalIsolated *job, uint64_t now_ms) {
    if (!job->stopping) {
        job->stopping = true;
        job->stop_started = now_ms;
        if (job->process.data >= 0) shutdown(job->process.data, SHUT_WR);
    }
}
#endif

void opal_isolated_cancel(OpalIsolated *job, uint64_t now_ms) {
    if (job->done || job->outcome.cancelled) return;
    int expected = ISOLATED_QUEUED;
    atomic_compare_exchange_strong(&job->launch, &expected, ISOLATED_SKIPPED);
    job->outcome.cancelled = true;
#if OPAL_ISOLATED_POSIX
    if (atomic_load_explicit(&job->launch, memory_order_acquire) == ISOLATED_PUBLISHED && !job->launch_error)
        opal_isolated_stop(job, now_ms);
#else
    (void)now_ms;
#endif
}

#if OPAL_ISOLATED_POSIX
/* Bound each owner turn, even when a child continuously emits diagnostics. */
enum { ISOLATED_IO_CHUNK = 65536, ISOLATED_DIAGNOSTICS_PER_TURN = 4 };

static void opal_isolated_note(OpalIsolated *job, OpalIsolatedStatus status, int os_error) {
    if (job->outcome.status == OPAL_ISOLATED_OK) {
        job->outcome.status = status;
        job->outcome.os_error = os_error;
    }
}

/* Only a fresh, successful live-child check authorizes escalation. */
static bool opal_isolated_reap(OpalIsolated *job) {
    if (job->process.pid <= 0) abort();
    int status;
    pid_t pid = waitpid(job->process.pid, &status, WNOHANG);
    if (pid == 0) return true;
    if (pid > 0 && (WIFEXITED(status) || WIFSIGNALED(status))) {
        job->process.pid = 0;
        if (WIFEXITED(status)) job->outcome.exit_code = WEXITSTATUS(status);
        if (WIFSIGNALED(status)) job->outcome.signal = WTERMSIG(status);
        job->outcome.terminated = job->kill_sent && job->outcome.signal == SIGKILL;
    } else if (pid < 0 && errno != EINTR) {
        /* A foreign reaper or automatic reap broke the host contract.
         * Retire this PID and discard even a fully received reply. */
        if (errno != ECHILD) abort();
        job->process.pid = 0;
        opal_isolated_note(job, OPAL_ISOLATED_COMMUNICATION_FAILURE, ECHILD);
        job->reply_state = ISOLATED_REPLY_UNCONFIRMED;
        opal_isolated_close(&job->process.data);
    }
    return false;
}

static void opal_isolated_send_input(OpalIsolated *job) {
    size_t left = OPAL_ISOLATED_HEADER_SIZE + job->input_size - job->sent;
    if (!left || job->process.data < 0 || job->stopping || !job->process.pid) return;
    size_t chunk = left < ISOLATED_IO_CHUNK ? left : ISOLATED_IO_CHUNK;
    ssize_t n = opal_isolated_write_ipc(job->process.data, job->request + job->sent, chunk);
    if (n >= 0) job->sent += (size_t)n;
    else if (errno != EAGAIN && errno != EINTR) job->stream_error = errno;
}

static void opal_isolated_parse_reply(OpalIsolated *job) {
    uint32_t tag = opal_isolated_read_word(job->reply_header + 4);
    uint32_t size = opal_isolated_read_word(job->reply_header + 8);
    bool application = tag == OPAL_ISOLATED_SUCCESS || tag == OPAL_ISOLATED_APPLICATION_ERROR;
    bool sent = job->sent == OPAL_ISOLATED_HEADER_SIZE + job->input_size;
    /* The empty acknowledgement also covers stop before dispatch. Notes
     * require an actual cancellation and a fully transmitted request. */
    bool stopped = tag == OPAL_ISOLATED_STOPPED && job->stopping &&
                   (!size || (sent && job->outcome.cancelled));
    bool valid = (application && sent) || stopped || (tag == OPAL_ISOLATED_WIRE_TRANSFER_FAILURE && !size);
    if (!valid || opal_isolated_read_word(job->reply_header) != OPAL_ISOLATED_MAGIC ||
        opal_isolated_read_word(job->reply_header + 12) != 0) {
        job->reply_state = ISOLATED_REPLY_MALFORMED;
    } else if (size > job->output_limit || tag == OPAL_ISOLATED_WIRE_TRANSFER_FAILURE) {
        opal_isolated_note(job, OPAL_ISOLATED_TRANSFER_FAILURE, 0);
    } else {
        job->reply_tag = tag;
        job->output_size = size;
        job->output = size ? malloc(size) : NULL;
        if (size && !job->output) abort();
        return;
    }
    opal_isolated_close(&job->process.data);
}

static void opal_isolated_end_reply(OpalIsolated *job) {
    /* EOF proves framing, or starts grace without yet classifying the exit.
     * EOF following our kill is not itself a protocol failure. */
    if (job->reply_tag && job->received == job->output_size)
        job->reply_state = ISOLATED_REPLY_FRAMED;
    else if (!job->kill_sent)
        job->reply_state = ISOLATED_REPLY_INCOMPLETE_EOF;
    opal_isolated_close(&job->process.data);
}

static void opal_isolated_receive(OpalIsolated *job) {
    int fd = job->process.data;
    if (fd < 0) return;
    uint8_t extra;
    bool reading_header = job->header_received < OPAL_ISOLATED_HEADER_SIZE;
    size_t left = reading_header ? OPAL_ISOLATED_HEADER_SIZE - job->header_received : job->output_size - job->received;
    uint8_t *bytes = reading_header ? job->reply_header + job->header_received :
                     left ? job->output + job->received : &extra;
    size_t chunk = !left ? 1 : left < ISOLATED_IO_CHUNK ? left : ISOLATED_IO_CHUNK;
    ssize_t n = recv(fd, bytes, chunk, MSG_DONTWAIT);
    if (n > 0) {
        if (reading_header) {
            job->header_received += (size_t)n;
            if (job->header_received == OPAL_ISOLATED_HEADER_SIZE) opal_isolated_parse_reply(job);
        } else if (left) {
            job->received += (size_t)n;
        } else {
            job->reply_state = ISOLATED_REPLY_MALFORMED;
            opal_isolated_close(&job->process.data);
        }
    } else if (!n) {
        opal_isolated_end_reply(job);
    } else if (errno != EINTR && (errno != EAGAIN || !job->process.pid)) {
        if (!job->stream_error) job->stream_error = errno;
        opal_isolated_close(&job->process.data);
    }
}

static void opal_isolated_drain_diagnostics(OpalIsolated *job, OpalIsolatedDiagnostic diagnostic, void *context) {
    int fd = job->process.diagnostics;
    if (fd < 0) return;
    uint8_t bytes[OPAL_ISOLATED_DIAGNOSTIC_LIMIT];
    for (unsigned i = 0; i < ISOLATED_DIAGNOSTICS_PER_TURN; ++i) {
        ssize_t n = recv(fd, bytes, sizeof(bytes), MSG_DONTWAIT | MSG_TRUNC);
        if (n <= 0) {
            if (!n || (errno != EAGAIN && errno != EINTR)) opal_isolated_close(&job->process.diagnostics);
            break;
        }
        if (diagnostic && (size_t)n <= sizeof(bytes)) diagnostic(context, bytes, (size_t)n);
    }
}

static void opal_isolated_escalate(OpalIsolated *job, uint64_t now_ms) {
    if (!job->stopping || !job->process.pid || job->kill_sent || now_ms - job->stop_started < job->pool->grace_ms)
        return;
    int status = opal_isolated_child_wait_policy();
    if (status) {
        opal_isolated_note(job, OPAL_ISOLATED_COMMUNICATION_FAILURE, status);
        return;
    }
    /* In particular, do not rely on the wait before a diagnostic callback.
     * With the host wait policy and sole reaper, the PID cannot be recycled
     * even if the child exits immediately after this check. */
    if (!opal_isolated_reap(job)) return;
    if (!kill(job->process.pid, SIGKILL)) job->kill_sent = true;
    else if (errno != ESRCH && errno != EINTR) opal_isolated_note(job, OPAL_ISOLATED_COMMUNICATION_FAILURE, errno);
}

static void opal_isolated_complete(OpalIsolated *job) {
    OpalIsolatedOutcome *result = &job->outcome;
    bool packet = job->reply_state == ISOLATED_REPLY_FRAMED;
    /* Protocol-driven shutdown is provisional: a genuine abnormal exit wins. */
    if (!result->terminated && (result->signal || result->exit_code)) {
        opal_isolated_note(job, OPAL_ISOLATED_UNEXPECTED_EXIT, 0);
    } else if (job->reply_state == ISOLATED_REPLY_MALFORMED ||
               (job->reply_state == ISOLATED_REPLY_INCOMPLETE_EOF && result->terminated)) {
        opal_isolated_note(job, OPAL_ISOLATED_COMMUNICATION_FAILURE, EPROTO);
    } else if (!result->terminated) {
        if (job->stream_error || (job->header_received && !packet)) {
            opal_isolated_note(job, OPAL_ISOLATED_COMMUNICATION_FAILURE, job->stream_error ? job->stream_error : EPROTO);
        } else if (!packet) {
            opal_isolated_note(job, OPAL_ISOLATED_UNEXPECTED_EXIT, 0);
        }
    }
    /* EOF establishes packet completeness independently of exit status. A
     * child can finish cleanup, seal its reply and then stall during exit.
     * Keep the notes for owner-side validation, never as a success packet. */
    bool stopped_notes = job->reply_tag == OPAL_ISOLATED_STOPPED && job->output_size;
    if (packet && (job->reply_tag == OPAL_ISOLATED_APPLICATION_ERROR || stopped_notes ||
                   (job->reply_tag == OPAL_ISOLATED_SUCCESS && !result->cancelled && result->status == OPAL_ISOLATED_OK))) {
        result->kind = (OpalIsolatedPacketKind)job->reply_tag;
        result->size = job->output_size;
        result->bytes = job->output;
    }
    result->unknown_outcome = !packet || job->reply_tag == OPAL_ISOLATED_STOPPED ||
                              result->terminated || result->status != OPAL_ISOLATED_OK;
    opal_isolated_close(&job->process.diagnostics);
}
#endif

bool opal_isolated_step(OpalIsolated *job, uint64_t now_ms, OpalIsolatedDiagnostic diagnostic, void *context) {
    if (job->done) return true;
    int launch = atomic_load_explicit(&job->launch, memory_order_acquire);
    if (launch == ISOLATED_SKIPPED) return job->done = true;
    if (launch != ISOLATED_PUBLISHED) return false;
    if (job->launch_error) {
        job->outcome.status = OPAL_ISOLATED_LAUNCH_FAILURE;
        job->outcome.os_error = job->launch_error;
        return job->done = true;
    }
#if OPAL_ISOLATED_POSIX
    if (job->outcome.cancelled) opal_isolated_stop(job, now_ms);
    if (job->process.pid) opal_isolated_reap(job);
    opal_isolated_send_input(job);
    opal_isolated_receive(job);
    if (job->reply_state == ISOLATED_REPLY_INCOMPLETE_EOF || job->reply_state == ISOLATED_REPLY_MALFORMED ||
        job->stream_error || job->outcome.status != OPAL_ISOLATED_OK)
        opal_isolated_stop(job, now_ms);
    opal_isolated_drain_diagnostics(job, diagnostic, context);
    opal_isolated_escalate(job, now_ms);
    if (job->process.pid || job->process.data >= 0) return false;
    opal_isolated_complete(job);
#else
    (void)now_ms;
    (void)diagnostic;
    (void)context;
#endif
    return job->done = true;
}

const OpalIsolatedOutcome *opal_isolated_outcome(const OpalIsolated *job) {
    return job->done ? &job->outcome : NULL;
}

OpalIsolatedInterest opal_isolated_interest(const OpalIsolated *job) {
#if OPAL_ISOLATED_POSIX
    if (!job->done && atomic_load_explicit(&job->launch, memory_order_acquire) == ISOLATED_PUBLISHED && !job->launch_error)
        return (OpalIsolatedInterest){job->process.data, job->process.diagnostics,
                                      job->process.pid && !job->stopping && job->sent < OPAL_ISOLATED_HEADER_SIZE + job->input_size};
#else
    (void)job;
#endif
    return (OpalIsolatedInterest){-1, -1, false};
}

void opal_isolated_release(OpalIsolated *job) {
    if (!job->done) abort();
#if OPAL_ISOLATED_POSIX
    free(job->output);
#endif
    job->pool->jobs--;
    job->pool->bytes -= job->input_size + job->output_limit;
    free(job);
}
