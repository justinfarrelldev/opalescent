#include "opal_portability.h"
#include "opal_isolated_service.h"
#include "opal_isolated_posix.h"

#if OPAL_ISOLATED_POSIX && !defined(OPAL_CHECKED_IMAGE)
#include <poll.h>
#include <pthread.h>
#include <stdatomic.h>
#include <time.h>

/* The gate protects queue links, state, diagnostics and publication. Never
 * hold it during spawn, IPC, OS wait, or an owner diagnostic callback. */
struct OpalIsolatedService {
    pthread_mutex_t gate;
    pthread_cond_t ready;
    OpalIsolatedPool *pool; /* Reservation accounting belongs to the scheduler owner. */
    OpalIsolatedServiceJob *first, *last;
    char *image;
    size_t worker_count;
    bool closing;
    pthread_t workers[];
};

enum { OPAL_ISOLATED_SERVICE_NOTES = 4 };
typedef struct { size_t size; uint8_t bytes[OPAL_ISOLATED_DIAGNOSTIC_LIMIT]; } OpalIsolatedServiceNote;
struct OpalIsolatedServiceJob {
    OpalIsolatedService *service;
    OpalIsolated *operation;
    OpalIsolatedServiceJob *prev, *next;
    enum { SERVICE_RESERVED, SERVICE_QUEUED, SERVICE_RUNNING, SERVICE_DONE } state;
    atomic_bool stop;
    OpalIsolatedOutcome result;
    size_t note_count;
    OpalIsolatedServiceNote notes[OPAL_ISOLATED_SERVICE_NOTES];
};

static void opal_isolated_service_lock(OpalIsolatedService *service) {
    if (pthread_mutex_lock(&service->gate)) abort();
}

static void opal_isolated_service_unlock(OpalIsolatedService *service) {
    if (pthread_mutex_unlock(&service->gate)) abort();
}

static void opal_isolated_service_unqueue(OpalIsolatedServiceJob *job) {
    OpalIsolatedService *service = job->service;
    if (job->prev) job->prev->next = job->next;
    else service->first = job->next;
    if (job->next) job->next->prev = job->prev;
    else service->last = job->prev;
    job->prev = job->next = NULL;
}

static uint64_t opal_isolated_service_now(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) abort();
    return (uint64_t)now.tv_sec * 1000u + (uint64_t)now.tv_nsec / 1000000u;
}

static bool opal_isolated_service_stopping(const OpalIsolatedServiceJob *job) {
    return atomic_load_explicit(&job->stop, memory_order_relaxed);
}

static void opal_isolated_service_note(void *context, const uint8_t *bytes, size_t size) {
    OpalIsolatedServiceJob *job = context;
    opal_isolated_service_lock(job->service);
    if (job->note_count < OPAL_ISOLATED_SERVICE_NOTES && size <= OPAL_ISOLATED_DIAGNOSTIC_LIMIT) {
        OpalIsolatedServiceNote *note = &job->notes[job->note_count++];
        memcpy(note->bytes, bytes, size);
        note->size = size;
    }
    opal_isolated_service_unlock(job->service);
}

static void opal_isolated_service_drive(OpalIsolatedServiceJob *job) {
    OpalIsolated *operation = job->operation;
    if (opal_isolated_service_stopping(job)) opal_isolated_cancel(operation, opal_isolated_service_now());
    opal_isolated_launch(operation, job->service->image);
    for (;;) {
        const uint64_t now = opal_isolated_service_now();
        if (opal_isolated_service_stopping(job)) opal_isolated_cancel(operation, now);
        if (opal_isolated_step(operation, now, opal_isolated_service_note, job)) return;
        OpalIsolatedInterest io = opal_isolated_interest(operation);
        struct pollfd fds[] = {{io.data, POLLIN | (io.want_write ? POLLOUT : 0), 0},
                               {io.diagnostics, POLLIN, 0}};
        /* A bounded idle tick observes stop and child exit even without IPC.
         * If poll itself fails, keep supervising without a busy loop. */
        if (poll(fds, 2, OPAL_ISOLATED_SERVICE_POLL_MS) < 0 && errno != EINTR)
            nanosleep(&(struct timespec){.tv_nsec = OPAL_ISOLATED_SERVICE_POLL_MS * 1000000L}, NULL);
    }
}

static void opal_isolated_service_publish(OpalIsolatedServiceJob *job) {
    job->result = *opal_isolated_outcome(job->operation);
    /* Cancellation can arrive between the worker's final turn and this
     * publication. Do not adopt a success, but keep real late failures. */
    if (opal_isolated_service_stopping(job)) {
        job->result.cancelled = true;
        if (job->result.kind == OPAL_ISOLATED_SUCCESS) {
            job->result.kind = OPAL_ISOLATED_NO_PACKET;
            job->result.bytes = NULL;
            job->result.size = 0;
        }
    }
    job->state = SERVICE_DONE;
}

static void *opal_isolated_service_worker(void *context) {
    OpalIsolatedService *service = context;
    opal_isolated_service_lock(service);
    for (;;) {
        while (!service->first && !service->closing) {
            if (pthread_cond_wait(&service->ready, &service->gate)) abort();
        }
        if (service->closing) break;
        OpalIsolatedServiceJob *job = service->first;
        opal_isolated_service_unqueue(job);
        job->state = SERVICE_RUNNING;
        opal_isolated_service_unlock(service);

        opal_isolated_service_drive(job);

        opal_isolated_service_lock(service);
        opal_isolated_service_publish(job);
        /* No access to job after publication; the scheduler owns it again. */
    }
    opal_isolated_service_unlock(service);
    return NULL;
}

static void opal_isolated_service_join(OpalIsolatedService *service) {
    opal_isolated_service_lock(service);
    service->closing = true;
    if (pthread_cond_broadcast(&service->ready)) abort();
    opal_isolated_service_unlock(service);
    for (size_t i = 0; i < service->worker_count; ++i)
        if (pthread_join(service->workers[i], NULL)) abort();
}

OpalIsolatedService *opal_isolated_service_new(const char *image, size_t workers,
    size_t jobs, size_t bytes, uint32_t grace_ms, int *os_error) {
    *os_error = EINVAL;
    if (!image || image[0] != '/' || !workers || workers > jobs || !bytes || !grace_ms ||
        workers > (SIZE_MAX - sizeof(OpalIsolatedService)) / sizeof(pthread_t)) return NULL;
    *os_error = ENOMEM;
    OpalIsolatedService *service = calloc(1, sizeof(*service) + workers * sizeof(*service->workers));
    if (!service) return NULL;
    service->image = strdup(image);
    if (!service->image) goto free_service;
    if ((*os_error = pthread_mutex_init(&service->gate, NULL))) goto free_image;
    if ((*os_error = pthread_cond_init(&service->ready, NULL))) goto drop_gate;

    /* Workers must not consume process-control signals intended for the
     * scheduler. The child launcher resets the child's mask/dispositions. */
    sigset_t blocked, original;
    if (sigemptyset(&blocked) || sigaddset(&blocked, SIGTSTP) || sigaddset(&blocked, SIGCONT) ||
        sigaddset(&blocked, SIGINT) || sigaddset(&blocked, SIGTERM)) abort();
    if ((*os_error = pthread_sigmask(SIG_BLOCK, &blocked, &original))) goto drop_ready;
    for (; service->worker_count < workers; ++service->worker_count) {
        *os_error = pthread_create(&service->workers[service->worker_count], NULL,
            opal_isolated_service_worker, service);
        if (*os_error) break;
    }
    if (pthread_sigmask(SIG_SETMASK, &original, NULL)) abort();
    if (!*os_error) {
        service->pool = opal_isolated_pool_new(jobs, bytes, grace_ms);
        return service;
    }
    opal_isolated_service_join(service);
drop_ready:
    if (pthread_cond_destroy(&service->ready)) abort();
drop_gate:
    if (pthread_mutex_destroy(&service->gate)) abort();
free_image:
    free(service->image);
free_service:
    free(service);
    return NULL;
}

void opal_isolated_service_drop(OpalIsolatedService *service) {
    if (!service) return;
    opal_isolated_pool_drop(service->pool); /* Proves no reservation/worker can still use it. */
    opal_isolated_service_join(service);
    if (pthread_cond_destroy(&service->ready) || pthread_mutex_destroy(&service->gate)) abort();
    free(service->image);
    free(service);
}

OpalIsolatedStatus opal_isolated_service_reserve(OpalIsolatedService *service, uint32_t entry,
    size_t input_size, size_t output_limit, OpalIsolatedServiceJob **out, uint8_t **input) {
    *out = NULL;
    OpalIsolated *operation;
    OpalIsolatedStatus status = opal_isolated_reserve(service->pool, entry, input_size,
        output_limit, &operation, input);
    if (status != OPAL_ISOLATED_OK) return status;
    OpalIsolatedServiceJob *job = calloc(1, sizeof(*job));
    if (!job) abort();
    job->service = service;
    job->operation = operation;
    job->state = SERVICE_RESERVED;
    atomic_init(&job->stop, false);
    *out = job;
    return OPAL_ISOLATED_OK;
}

void opal_isolated_service_submit(OpalIsolatedServiceJob *job) {
    OpalIsolatedService *service = job->service;
    opal_isolated_service_lock(service);
    if (job->state != SERVICE_RESERVED) abort();
    job->prev = service->last;
    if (service->last) service->last->next = job;
    else service->first = job;
    service->last = job;
    job->state = SERVICE_QUEUED;
    if (pthread_cond_signal(&service->ready)) abort();
    opal_isolated_service_unlock(service);
}

void opal_isolated_service_cancel(OpalIsolatedServiceJob *job) {
    OpalIsolatedService *service = job->service;
    opal_isolated_service_lock(service);
    if (job->state != SERVICE_DONE) atomic_store_explicit(&job->stop, true, memory_order_relaxed);
    if (job->state == SERVICE_RESERVED || job->state == SERVICE_QUEUED) {
        if (job->state == SERVICE_QUEUED) opal_isolated_service_unqueue(job);
        /* Exclusively unclaimed: these calls take the host's skip path,
         * doing no spawn, IPC, clock read or wait on the scheduler. */
        opal_isolated_cancel(job->operation, 0);
        if (!opal_isolated_step(job->operation, 0, NULL, NULL)) abort();
        opal_isolated_service_publish(job);
    }
    opal_isolated_service_unlock(service);
}

const OpalIsolatedOutcome *opal_isolated_service_poll(OpalIsolatedServiceJob *job,
    OpalIsolatedDiagnostic diagnostic, void *context) {
    OpalIsolatedServiceNote notes[OPAL_ISOLATED_SERVICE_NOTES];
    opal_isolated_service_lock(job->service);
    size_t count = diagnostic ? job->note_count : 0;
    if (count) memcpy(notes, job->notes, count * sizeof(*notes));
    job->note_count = 0;
    bool done = job->state == SERVICE_DONE;
    opal_isolated_service_unlock(job->service);
    for (size_t i = 0; i < count; ++i) diagnostic(context, notes[i].bytes, notes[i].size);
    return done ? &job->result : NULL;
}

void opal_isolated_service_release(OpalIsolatedServiceJob *job) {
    opal_isolated_service_lock(job->service);
    if (job->state != SERVICE_DONE) abort();
    opal_isolated_service_unlock(job->service);
    opal_isolated_release(job->operation);
    free(job);
}
#else
OpalIsolatedService *opal_isolated_service_new(const char *image, size_t workers,
    size_t jobs, size_t bytes, uint32_t grace_ms, int *os_error) {
    (void)image; (void)workers; (void)jobs; (void)bytes; (void)grace_ms;
    *os_error = ENOSYS;
    return NULL;
}
void opal_isolated_service_drop(OpalIsolatedService *service) { if (service) abort(); }
OpalIsolatedStatus opal_isolated_service_reserve(OpalIsolatedService *service, uint32_t entry,
    size_t input_size, size_t output_limit, OpalIsolatedServiceJob **job, uint8_t **input) {
    (void)service; (void)entry; (void)input_size; (void)output_limit;
    *job = NULL;
    *input = NULL;
    return OPAL_ISOLATED_LAUNCH_FAILURE;
}
void opal_isolated_service_submit(OpalIsolatedServiceJob *job) { (void)job; abort(); }
void opal_isolated_service_cancel(OpalIsolatedServiceJob *job) { (void)job; abort(); }
const OpalIsolatedOutcome *opal_isolated_service_poll(OpalIsolatedServiceJob *job,
    OpalIsolatedDiagnostic diagnostic, void *context) {
    (void)job; (void)diagnostic; (void)context;
    abort();
}
void opal_isolated_service_release(OpalIsolatedServiceJob *job) { (void)job; abort(); }
#endif
