#include "../runtime/opal_portability.h"
#include "../runtime/opal_isolated_service.h"
#include <assert.h>

#if !defined(OPAL_CHECKED_IMAGE)
#include "../runtime/opal_isolated_posix.h"
#include <poll.h>
#include <pthread.h>
#include <time.h>

static pthread_t owner;
static pthread_mutex_t launches = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t launch_changed = PTHREAD_COND_INITIALIZER;
static bool hold_launch;
static unsigned launched;
static pid_t pids[16];
static unsigned thread_attempts, joined_threads, fail_thread_at;

int __real_pthread_create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
int __wrap_pthread_create(pthread_t *thread, const pthread_attr_t *attr, void *(*run)(void *), void *context) {
    if (++thread_attempts == fail_thread_at) return EAGAIN;
    return __real_pthread_create(thread, attr, run, context);
}

int __real_pthread_join(pthread_t, void **);
int __wrap_pthread_join(pthread_t thread, void **value) {
    int status = __real_pthread_join(thread, value);
    if (!status) ++joined_threads;
    return status;
}

int __real_posix_spawn(pid_t *, const char *, const posix_spawn_file_actions_t *,
    const posix_spawnattr_t *, char *const[], char *const[]);
int __wrap_posix_spawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *actions,
    const posix_spawnattr_t *attrs, char *const args[], char *const env[]) {
    assert(!pthread_equal(pthread_self(), owner));
    assert(!pthread_mutex_lock(&launches));
    const unsigned index = launched++;
    assert(index < sizeof(pids) / sizeof(*pids));
    assert(!pthread_cond_signal(&launch_changed));
    while (hold_launch) assert(!pthread_cond_wait(&launch_changed, &launches));
    assert(!pthread_mutex_unlock(&launches));
    const int status = __real_posix_spawn(pid, path, actions, attrs, args, env);
    if (!status) pids[index] = *pid;
    return status;
}

pid_t __real_waitpid(pid_t, int *, int);
pid_t __wrap_waitpid(pid_t pid, int *status, int flags) {
    assert(!pthread_equal(pthread_self(), owner));
    return __real_waitpid(pid, status, flags);
}

static unsigned launch_count(void) {
    assert(!pthread_mutex_lock(&launches));
    const unsigned count = launched;
    assert(!pthread_mutex_unlock(&launches));
    return count;
}

static void set_launch_gate(bool hold) {
    assert(!pthread_mutex_lock(&launches));
    hold_launch = hold;
    assert(!pthread_cond_broadcast(&launch_changed));
    assert(!pthread_mutex_unlock(&launches));
}

static void wait_entered_launch(unsigned count) {
    assert(!pthread_mutex_lock(&launches));
    while (launched < count) assert(!pthread_cond_wait(&launch_changed, &launches));
    assert(!pthread_mutex_unlock(&launches));
}

static void assert_reaped(unsigned begin, unsigned end) {
    for (unsigned i = begin; i < end; ++i) {
        int status;
        assert(pids[i] > 0 && __real_waitpid(pids[i], &status, WNOHANG) == -1 && errno == ECHILD);
    }
}

enum { ECHO = 1, COOPERATIVE, UNCOOPERATIVE };

static void dispatch(OpalIsolatedChild *child, uint32_t entry, const uint8_t *bytes, size_t size) {
    if (entry == ECHO) {
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_SUCCESS, bytes, size));
        return;
    }
    alarm(5); /* Bound the subprocess even if the harness fails an assertion. */
    const uint8_t marker = (uint8_t)entry;
    assert(opal_isolated_child_diagnostic(child, &marker, 1));
    if (entry == UNCOOPERATIVE) for (;;) pause();
    assert(entry == COOPERATIVE);
    struct pollfd stop = {OPAL_ISOLATED_CHILD_DATA, POLLIN, 0};
    assert(poll(&stop, 1, 3000) == 1 && opal_isolated_child_stopping(child));
    const uint8_t failure[] = {0, 0xfe, 0x37};
    assert(opal_isolated_child_reply(child, OPAL_ISOLATED_APPLICATION_ERROR, failure, sizeof(failure)));
}

static OpalIsolatedService *service_new(const char *image, size_t workers, size_t jobs, size_t bytes) {
    int error = -1;
    OpalIsolatedService *service = opal_isolated_service_new(image, workers, jobs, bytes, 30, &error);
    assert(service && !error);
    return service;
}

static OpalIsolatedServiceJob *reserve(OpalIsolatedService *service, uint32_t entry,
    size_t size, size_t limit, uint8_t **input) {
    OpalIsolatedServiceJob *job = NULL;
    assert(opal_isolated_service_reserve(service, entry, size, limit, &job, input) == OPAL_ISOLATED_OK);
    assert(job && *input);
    return job;
}

static void expect_rejected(OpalIsolatedService *service, uint32_t entry, size_t size, size_t limit,
    OpalIsolatedStatus status) {
    OpalIsolatedServiceJob *job = (void *)service;
    uint8_t *input = (void *)service;
    assert(opal_isolated_service_reserve(service, entry, size, limit, &job, &input) == status);
    assert(!job && !input);
}

static void tick(void) {
    nanosleep(&(struct timespec){.tv_nsec = 1000000}, NULL);
}

static const OpalIsolatedOutcome *finish(OpalIsolatedServiceJob *job) {
    for (unsigned i = 0; i < 3000; ++i) {
        const OpalIsolatedOutcome *outcome = opal_isolated_service_poll(job, NULL, NULL);
        if (outcome) return outcome;
        tick();
    }
    assert(!"operation remained pending");
    return NULL;
}

static void ready_note(void *context, const uint8_t *bytes, size_t size) {
    assert(pthread_equal(pthread_self(), owner));
    uint8_t *seen = context;
    assert(!*seen && size == 1);
    *seen = bytes[0];
}

static void wait_ready(OpalIsolatedServiceJob *job, uint8_t marker) {
    uint8_t seen = 0;
    for (unsigned i = 0; !seen && i < 3000; ++i) {
        assert(!opal_isolated_service_poll(job, ready_note, &seen));
        if (!seen) tick();
    }
    assert(seen == marker);
}

static void queued_removal_and_budget(const char *image) {
    const unsigned first_spawn = launch_count();
    OpalIsolatedService *service = service_new(image, 1, 3, 8);
    uint8_t *input;
    expect_rejected(service, 0, 0, 0, OPAL_ISOLATED_TRANSFER_FAILURE);
    expect_rejected(service, ECHO, 5, 4, OPAL_ISOLATED_TRANSFER_FAILURE);
    expect_rejected(service, ECHO, SIZE_MAX, 0, OPAL_ISOLATED_TRANSFER_FAILURE);
    OpalIsolatedServiceJob *running = reserve(service, ECHO, 2, 2, &input);
    input[0] = 0;
    input[1] = 0xfe;
    assert(!opal_isolated_service_poll(running, NULL, NULL));
    set_launch_gate(true);
    opal_isolated_service_submit(running);
    wait_entered_launch(first_spawn + 1);

    OpalIsolatedServiceJob *queued = reserve(service, ECHO, 1, 3, &input);
    opal_isolated_service_submit(queued);
    expect_rejected(service, ECHO, 1, 0, OPAL_ISOLATED_WAIT);
    OpalIsolatedServiceJob *reserved = reserve(service, ECHO, 0, 0, &input);
    expect_rejected(service, ECHO, 0, 0, OPAL_ISOLATED_WAIT);
    opal_isolated_service_cancel(reserved);
    opal_isolated_service_cancel(queued);
    opal_isolated_service_cancel(queued);
    const OpalIsolatedOutcome *stopped = opal_isolated_service_poll(queued, NULL, NULL);
    assert(stopped && stopped->status == OPAL_ISOLATED_OK && stopped->cancelled && !stopped->unknown_outcome);
    assert(stopped->kind == OPAL_ISOLATED_NO_PACKET && !stopped->size && !stopped->bytes);
    assert(opal_isolated_service_poll(reserved, NULL, NULL)->cancelled);
    opal_isolated_service_release(reserved);
    expect_rejected(service, ECHO, 1, 0, OPAL_ISOLATED_WAIT);
    opal_isolated_service_release(queued);

    OpalIsolatedServiceJob *next = reserve(service, ECHO, 1, 2, &input);
    input[0] = 0x37;
    opal_isolated_service_submit(next);
    set_launch_gate(false);
    const OpalIsolatedOutcome *success = finish(running);
    assert(success->status == OPAL_ISOLATED_OK && success->kind == OPAL_ISOLATED_SUCCESS);
    opal_isolated_service_cancel(running); /* Completion is immutable once published. */
    assert(!success->cancelled && success->size == 2 && success->bytes[0] == 0 && success->bytes[1] == 0xfe);
    const OpalIsolatedOutcome *other = finish(next);
    assert(other->kind == OPAL_ISOLATED_SUCCESS && other->size == 1 && other->bytes[0] == 0x37);
    expect_rejected(service, ECHO, 2, 0, OPAL_ISOLATED_WAIT);
    assert_reaped(first_spawn, first_spawn + 2);
    assert(launch_count() == first_spawn + 2);
    opal_isolated_service_release(next);
    assert(success->bytes[1] == 0xfe);
    opal_isolated_service_release(running);
    opal_isolated_service_drop(service);
}

static void running_stop_and_reap(const char *image) {
    const unsigned first_spawn = launch_count();
    OpalIsolatedService *service = service_new(image, 2, 3, 64);
    uint8_t *input;
    OpalIsolatedServiceJob *cooperative = reserve(service, COOPERATIVE, 0, 8, &input);
    OpalIsolatedServiceJob *stuck = reserve(service, UNCOOPERATIVE, 0, 8, &input);
    opal_isolated_service_submit(cooperative);
    opal_isolated_service_submit(stuck);
    wait_ready(cooperative, COOPERATIVE);
    wait_ready(stuck, UNCOOPERATIVE);
    opal_isolated_service_cancel(stuck);
    const OpalIsolatedOutcome *killed = finish(stuck);
    assert(killed->status == OPAL_ISOLATED_OK && killed->cancelled && killed->terminated);
    assert(killed->unknown_outcome && killed->signal == SIGKILL && killed->kind == OPAL_ISOLATED_NO_PACKET);
    assert(!opal_isolated_service_poll(cooperative, NULL, NULL));
    opal_isolated_service_cancel(cooperative);
    const OpalIsolatedOutcome *late = finish(cooperative);
    assert(late->status == OPAL_ISOLATED_OK && late->cancelled && !late->terminated);
    assert(late->kind == OPAL_ISOLATED_APPLICATION_ERROR && late->size == 3);
    assert(!memcmp(late->bytes, (uint8_t[]){0, 0xfe, 0x37}, 3));
    assert_reaped(first_spawn, first_spawn + 2);
    opal_isolated_service_release(cooperative);
    opal_isolated_service_release(stuck);
    opal_isolated_service_drop(service);
}

static void cancel_during_launch(const char *image) {
    const unsigned first_spawn = launch_count();
    OpalIsolatedService *service = service_new(image, 1, 1, 8);
    uint8_t *input;
    OpalIsolatedServiceJob *job = reserve(service, ECHO, 0, 0, &input);
    set_launch_gate(true);
    opal_isolated_service_submit(job);
    wait_entered_launch(first_spawn + 1);
    opal_isolated_service_cancel(job);
    assert(!opal_isolated_service_poll(job, NULL, NULL));
    set_launch_gate(false);
    const OpalIsolatedOutcome *stopped = finish(job);
    assert(stopped->status == OPAL_ISOLATED_OK && stopped->cancelled && stopped->unknown_outcome);
    assert(stopped->kind == OPAL_ISOLATED_NO_PACKET);
    assert_reaped(first_spawn, first_spawn + 1);
    opal_isolated_service_release(job);
    opal_isolated_service_drop(service);
}

static void startup_and_launch_failures(const char *image) {
    const unsigned before = joined_threads;
    fail_thread_at = thread_attempts + 2;
    int error = -1;
    assert(!opal_isolated_service_new(image, 2, 2, 64, 30, &error) && error == EAGAIN);
    assert(joined_threads == before + 1);
    assert(!opal_isolated_service_new("relative", 1, 1, 64, 30, &error) && error == EINVAL);

    OpalIsolatedService *service = service_new("/", 1, 1, 64);
    uint8_t *input;
    OpalIsolatedServiceJob *job = reserve(service, ECHO, 0, 0, &input);
    opal_isolated_service_submit(job);
    const OpalIsolatedOutcome *failed = finish(job);
    assert(failed->status == OPAL_ISOLATED_LAUNCH_FAILURE && failed->os_error == EACCES);
    assert(!failed->unknown_outcome && failed->kind == OPAL_ISOLATED_NO_PACKET);
    opal_isolated_service_release(job);
    opal_isolated_service_drop(service);
}

int main(int argc, char **argv) {
    if (opal_isolated_child_requested(argc, argv)) return opal_isolated_child_main(dispatch);
    owner = pthread_self();
    assert(argv[0][0] == '/');
    queued_removal_and_budget(argv[0]);
    running_stop_and_reap(argv[0]);
    cancel_during_launch(argv[0]);
    startup_and_launch_failures(argv[0]);
    return 0;
}
#else
int main(void) {
    int error = -1;
    assert(!opal_isolated_service_new("/not-an-executable", 1, 1, 64, 1, &error));
    assert(error == ENOSYS);
    opal_isolated_service_drop(NULL);
    return 0;
}
#endif
