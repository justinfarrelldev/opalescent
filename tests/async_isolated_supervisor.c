#define _GNU_SOURCE
#include "../runtime/opal_isolated.h"
#include "../runtime/opal_isolated_posix.h"
#include "../runtime/opal_isolated_wire.h"
#include <assert.h>
#include <poll.h>
#include <string.h>

enum {
    STOP_THEN_EXIT_NONZERO = 4,
    STOP_THEN_EXIT_ZERO = 10,
    CLOSE_WITHOUT_REPLY,
    CLOSE_WITH_PARTIAL_REPLY,
    TRAILING_APPLICATION_ERROR,
    REAP_DURING_DIAGNOSTIC,
    MALFORMED_REPLY_THEN_EXIT,
};

static unsigned kill_calls;
int __real_kill(pid_t pid, int signal);
int __wrap_kill(pid_t pid, int signal) {
    assert(pid > 0 && signal == SIGKILL);
    ++kill_calls;
    return __real_kill(pid, signal);
}

static bool interrupt_nonblocking_wait;
pid_t __real_waitpid(pid_t pid, int *status, int options);
pid_t __wrap_waitpid(pid_t pid, int *status, int options) {
    if (interrupt_nonblocking_wait && options == WNOHANG) {
        errno = EINTR;
        return -1;
    }
    return __real_waitpid(pid, status, options);
}

static void wait_for_stop(OpalIsolatedChild *child) {
    struct pollfd pending = {OPAL_ISOLATED_CHILD_DATA, POLLIN, 0};
    assert(poll(&pending, 1, 3000) == 1);
    assert(opal_isolated_child_stopping(child));
}

static void dispatch(OpalIsolatedChild *child, uint32_t entry, const uint8_t *bytes, size_t size) {
    const uint8_t note[] = "late failure";
    switch (entry) {
    case 1:
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_SUCCESS, bytes, size));
        return;
    case 2:
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        wait_for_stop(child);
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_APPLICATION_ERROR, note, sizeof(note)));
        return;
    case 3:
        alarm(5);
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        for (;;) pause();
    case STOP_THEN_EXIT_NONZERO:
    case STOP_THEN_EXIT_ZERO:
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        wait_for_stop(child);
        _exit(entry == STOP_THEN_EXIT_NONZERO ? 9 : 0);
    case 5:
        assert(!opal_isolated_child_reply(child, OPAL_ISOLATED_SUCCESS, note, sizeof(note)));
        return;
    case 6:
    case 7:
    case 8: {
        uint8_t header[OPAL_ISOLATED_HEADER_SIZE];
        opal_isolated_header(header, OPAL_ISOLATED_SUCCESS, entry == 8 ? 2 : UINT32_MAX, 0);
        if (entry == 6) header[0] = 0;
        const size_t sent = entry == 8 ? 2 : sizeof(header);
        assert(send(OPAL_ISOLATED_CHILD_DATA, header, sent, MSG_NOSIGNAL) == (ssize_t)sent);
        _exit(0);
    }
    case 9: {
        unsigned dropped = 0;
        for (unsigned i = 0; i < 256; ++i)
            dropped += !opal_isolated_child_diagnostic(child, (const uint8_t *)"d", 1);
        assert(dropped > 0);
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_SUCCESS, NULL, 0));
        return;
    }
    case CLOSE_WITHOUT_REPLY:
    case CLOSE_WITH_PARTIAL_REPLY:
        if (entry == CLOSE_WITH_PARTIAL_REPLY) {
            uint8_t header[OPAL_ISOLATED_HEADER_SIZE];
            opal_isolated_header(header, OPAL_ISOLATED_APPLICATION_ERROR, sizeof(note), 0);
            assert(send(OPAL_ISOLATED_CHILD_DATA, header, sizeof(header), MSG_NOSIGNAL) == (ssize_t)sizeof(header));
            assert(send(OPAL_ISOLATED_CHILD_DATA, note, 1, MSG_NOSIGNAL) == 1);
        }
        assert(close(OPAL_ISOLATED_CHILD_DATA) == 0);
        alarm(5); /* Bound the child lifetime even if the probe aborts. */
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        for (;;) pause();
    case TRAILING_APPLICATION_ERROR:
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        wait_for_stop(child);
        assert(opal_isolated_child_reply(child, OPAL_ISOLATED_APPLICATION_ERROR, note, sizeof(note)));
        assert(send(OPAL_ISOLATED_CHILD_DATA, "!", 1, MSG_NOSIGNAL) == 1);
        return;
    case REAP_DURING_DIAGNOSTIC: {
        struct pollfd ready = {OPAL_ISOLATED_CHILD_DIAGNOSTICS, POLLIN, 0};
        char byte;
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        assert(poll(&ready, 1, 3000) == 1);
        assert(recv(ready.fd, &byte, 1, 0) == 1 && byte == '!');
        _exit(0);
    }
    case MALFORMED_REPLY_THEN_EXIT: {
        uint8_t header[OPAL_ISOLATED_HEADER_SIZE];
        opal_isolated_header(header, OPAL_ISOLATED_APPLICATION_ERROR, 0, 0);
        header[0] = 0;
        assert(send(OPAL_ISOLATED_CHILD_DATA, header, sizeof(header), MSG_NOSIGNAL) == (ssize_t)sizeof(header));
        wait_for_stop(child);
        assert(size == 1);
        if (bytes[0]) assert(raise(SIGTERM) == 0);
        _exit(9);
    }
    default:
        assert(opal_isolated_child_transfer_failure(child));
    }
}

static OpalIsolated *reserve(OpalIsolatedPool *pool, uint32_t entry, size_t size, size_t limit, uint8_t **input) {
    OpalIsolated *job = NULL;
    assert(opal_isolated_reserve(pool, entry, size, limit, &job, input) == OPAL_ISOLATED_OK);
    return job;
}

static void ready_diagnostic(void *context, const uint8_t *bytes, size_t size) {
    assert(size == 1 && bytes[0] == 'r');
    *(bool *)context = true;
}

static void wait_io(OpalIsolated *job) {
    OpalIsolatedInterest interest = opal_isolated_interest(job);
    struct pollfd fds[] = {{interest.data, POLLIN | (interest.want_write ? POLLOUT : 0), 0},
                           {interest.diagnostics, POLLIN, 0}};
    assert(poll(fds, 2, 5) >= 0);
}

static void wait_started(OpalIsolated *job) {
    bool ready = false;
    for (int turn = 0; !ready && turn < 600; ++turn) {
        assert(!opal_isolated_step(job, 0, ready_diagnostic, &ready));
        if (!ready) wait_io(job);
    }
    assert(ready);
}

static const OpalIsolatedOutcome *finish(OpalIsolated *job, uint64_t now) {
    for (int turn = 0; turn < 600; ++turn) {
        if (opal_isolated_step(job, now, NULL, NULL)) return opal_isolated_outcome(job);
        wait_io(job);
    }
    assert(!"process remained pending");
    return NULL;
}

static void admission_and_transfer(const char *image) {
    enum { bytes = 1024 * 1024 };
    OpalIsolatedPool *pool = opal_isolated_pool_new(2, 2 * bytes, 10);
    uint8_t *input;
    OpalIsolated *job = reserve(pool, 1, bytes, bytes, &input), *next = NULL;
    for (size_t i = 0; i < bytes; ++i) input[i] = (uint8_t)(i % 251);
    assert(opal_isolated_reserve(pool, 1, 1, 1, &next, &input) == OPAL_ISOLATED_WAIT);
    assert(opal_isolated_reserve(pool, 1, bytes + 1, bytes, &next, &input) == OPAL_ISOLATED_TRANSFER_FAILURE);
    assert(!next && !input);
    opal_isolated_launch(job, image);
    const OpalIsolatedOutcome *result = finish(job, 0);
    assert(result->status == OPAL_ISOLATED_OK && result->kind == OPAL_ISOLATED_SUCCESS);
    assert(result->size == bytes && !result->unknown_outcome);
    for (size_t i = 0; i < result->size; ++i) assert(result->bytes[i] == (uint8_t)(i % 251));
    assert(opal_isolated_reserve(pool, 1, 1, 1, &next, &input) == OPAL_ISOLATED_WAIT);
    opal_isolated_release(job);
    next = reserve(pool, 1, 0, 0, &input);
    opal_isolated_cancel(next, 0);
    opal_isolated_launch(next, "/never-resolve-this-image");
    result = finish(next, 0);
    assert(result->cancelled && result->status == OPAL_ISOLATED_OK && !result->unknown_outcome);
    opal_isolated_release(next);
    next = reserve(pool, 1, 1, 1, &input);
    opal_isolated_launch(next, image);
    opal_isolated_cancel(next, 0);
    result = finish(next, 0);
    assert(result->cancelled && !result->terminated && result->unknown_outcome);
    assert(result->status == OPAL_ISOLATED_OK && result->kind == OPAL_ISOLATED_NO_PACKET);
    opal_isolated_release(next);
    next = reserve(pool, 9, 0, 0, &input);
    opal_isolated_launch(next, image);
    struct pollfd reply_ready = {opal_isolated_interest(next).data, POLLIN, 0};
    assert(!opal_isolated_step(next, 0, NULL, NULL));
    assert(poll(&reply_ready, 1, 3000) == 1);
    assert(finish(next, 0)->kind == OPAL_ISOLATED_SUCCESS);
    opal_isolated_release(next);
    opal_isolated_pool_drop(pool);
}

static void cancel_and_join(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(2, 128, 10);
    uint8_t *input;
    OpalIsolated *cooperative = reserve(pool, 2, 0, 32, &input);
    OpalIsolated *stuck = reserve(pool, 3, 0, 32, &input);
    OpalIsolated *queued = NULL;
    assert(opal_isolated_reserve(pool, 1, 0, 0, &queued, &input) == OPAL_ISOLATED_WAIT);
    opal_isolated_launch(cooperative, image);
    opal_isolated_launch(stuck, image);
    wait_started(cooperative);
    wait_started(stuck);
    opal_isolated_cancel(stuck, 20);
    assert(!opal_isolated_step(stuck, 29, NULL, NULL));
    opal_isolated_cancel(stuck, 29); /* Must not extend grace. */
    assert(!opal_isolated_step(stuck, 30, NULL, NULL));
    struct pollfd data = {opal_isolated_interest(stuck).data, POLLIN, 0};
    assert(poll(&data, 1, 3000) == 1);
    /* EOF during a supervisor kill is not a new protocol failure, even if
     * IPC teardown is visible before the owner can collect the exit status. */
    interrupt_nonblocking_wait = true;
    assert(!opal_isolated_step(stuck, 30, NULL, NULL));
    interrupt_nonblocking_wait = false;
    const OpalIsolatedOutcome *result = finish(stuck, 30);
    assert(result->cancelled && result->terminated && result->unknown_outcome);
    assert(result->status == OPAL_ISOLATED_OK && result->kind == OPAL_ISOLATED_NO_PACKET);
    opal_isolated_release(stuck);
    assert(!opal_isolated_step(cooperative, 30, NULL, NULL));
    opal_isolated_cancel(cooperative, 30);
    result = finish(cooperative, 39);
    assert(result->cancelled && !result->terminated && result->status == OPAL_ISOLATED_OK);
    assert(result->kind == OPAL_ISOLATED_APPLICATION_ERROR && result->size == sizeof("late failure"));
    assert(!memcmp(result->bytes, "late failure", result->size));
    opal_isolated_release(cooperative);
    opal_isolated_pool_drop(pool);
}

static void incomplete_eof_stops_and_reaps(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 64, 10);
    uint8_t *input;
    for (uint32_t entry = CLOSE_WITHOUT_REPLY; entry <= CLOSE_WITH_PARTIAL_REPLY; ++entry) {
        OpalIsolated *job = reserve(pool, entry, 0, 32, &input), *waiting;
        opal_isolated_launch(job, image);
        wait_started(job);
        for (int turn = 0; opal_isolated_interest(job).data >= 0 && turn < 5; ++turn)
            assert(!opal_isolated_step(job, 0, NULL, NULL));
        assert(opal_isolated_interest(job).data == -1);
        assert(opal_isolated_reserve(pool, 1, 0, 0, &waiting, &input) == OPAL_ISOLATED_WAIT);
        unsigned before = kill_calls;
        assert(!opal_isolated_step(job, 9, NULL, NULL) && kill_calls == before);
        const OpalIsolatedOutcome *result = finish(job, 10);
        assert(kill_calls == before + 1 && result->terminated && result->unknown_outcome);
        assert(!result->cancelled && result->status == OPAL_ISOLATED_COMMUNICATION_FAILURE && result->os_error == EPROTO);
        assert(result->kind == OPAL_ISOLATED_NO_PACKET && !result->bytes && !result->size);
        opal_isolated_release(job);
    }
    opal_isolated_pool_drop(pool);
}

static void incomplete_eof_before_reap_preserves_exit(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 64, 10);
    uint8_t *input;
    const uint32_t entries[] = {STOP_THEN_EXIT_NONZERO, STOP_THEN_EXIT_ZERO};
    for (size_t i = 0; i < sizeof(entries) / sizeof(*entries); ++i) {
        OpalIsolated *job = reserve(pool, entries[i], 0, 0, &input);
        opal_isolated_launch(job, image);
        wait_started(job);
        struct pollfd eof = {opal_isolated_interest(job).data, POLLIN, 0};
        opal_isolated_cancel(job, 0);
        assert(poll(&eof, 1, 3000) == 1);

        /* Observe socket teardown when the owner still cannot collect status. */
        interrupt_nonblocking_wait = true;
        assert(!opal_isolated_step(job, 0, NULL, NULL));
        assert(opal_isolated_interest(job).data == -1);
        assert(!opal_isolated_outcome(job));
        interrupt_nonblocking_wait = false;

        unsigned before = kill_calls;
        const OpalIsolatedOutcome *result = finish(job, 9);
        assert(kill_calls == before && result->cancelled && !result->terminated && result->unknown_outcome);
        assert(result->status == OPAL_ISOLATED_UNEXPECTED_EXIT && result->os_error == 0);
        assert(result->exit_code == (entries[i] == STOP_THEN_EXIT_NONZERO ? 9 : 0) && !result->signal);
        assert(result->kind == OPAL_ISOLATED_NO_PACKET && !result->bytes && !result->size);
        opal_isolated_release(job);
    }
    opal_isolated_pool_drop(pool);
}

static void malformed_reply_stop_preserves_exit(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 64, 10);
    uint8_t *input;
    for (unsigned signaled = 0; signaled <= 1; ++signaled) {
        OpalIsolated *job = reserve(pool, MALFORMED_REPLY_THEN_EXIT, 1, 0, &input);
        *input = (uint8_t)signaled;
        opal_isolated_launch(job, image);
        unsigned before = kill_calls;
        const OpalIsolatedOutcome *result = finish(job, 0);
        assert(kill_calls == before && !result->cancelled && !result->terminated && result->unknown_outcome);
        assert(result->status == OPAL_ISOLATED_UNEXPECTED_EXIT && result->os_error == 0);
        assert(result->exit_code == (signaled ? 0 : 9) && result->signal == (signaled ? SIGTERM : 0));
        assert(result->kind == OPAL_ISOLATED_NO_PACKET && !result->bytes && !result->size);
        opal_isolated_release(job);
    }
    opal_isolated_pool_drop(pool);
}

static void trailing_application_error_is_not_a_packet(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 64, 10);
    uint8_t *input;
    OpalIsolated *job = reserve(pool, TRAILING_APPLICATION_ERROR, 0, 32, &input);
    opal_isolated_launch(job, image);
    wait_started(job);
    opal_isolated_cancel(job, 0);
    const OpalIsolatedOutcome *result = finish(job, 9);
    assert(result->cancelled && result->unknown_outcome && !result->terminated);
    assert(result->status == OPAL_ISOLATED_COMMUNICATION_FAILURE && result->os_error == EPROTO);
    assert(result->kind == OPAL_ISOLATED_NO_PACKET && !result->bytes && !result->size);
    opal_isolated_release(job);
    opal_isolated_pool_drop(pool);
}

static void changed_sigchld_policy_prevents_escalation(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 64, 10);
    uint8_t *input;
    OpalIsolated *job = reserve(pool, 3, 0, 0, &input);
    opal_isolated_launch(job, image);
    wait_started(job);
    opal_isolated_cancel(job, 0);
    struct sigaction ignore = {.sa_handler = SIG_IGN}, original;
    unsigned before = kill_calls;
    assert(sigaction(SIGCHLD, &ignore, &original) == 0);
    assert(!opal_isolated_step(job, 10, NULL, NULL));
    assert(sigaction(SIGCHLD, &original, NULL) == 0);
    assert(kill_calls == before);
    const OpalIsolatedOutcome *result = finish(job, 10);
    assert(kill_calls == before + 1 && result->signal == SIGKILL && result->terminated);
    assert(result->cancelled && result->unknown_outcome);
    assert(result->status == OPAL_ISOLATED_COMMUNICATION_FAILURE && result->os_error == ENOTSUP);
    opal_isolated_release(job);
    opal_isolated_pool_drop(pool);
}

static void lost_reap_prevents_packet_adoption(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 64, 10);
    uint8_t *input;
    OpalIsolated *job = reserve(pool, 2, 0, 32, &input);
    opal_isolated_launch(job, image);
    wait_started(job);
    opal_isolated_cancel(job, 0);
    int status;
    assert(waitpid(-1, &status, 0) > 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    unsigned before = kill_calls;
    const OpalIsolatedOutcome *result = finish(job, 10);
    assert(kill_calls == before && result->cancelled && !result->terminated && result->unknown_outcome);
    assert(result->status == OPAL_ISOLATED_COMMUNICATION_FAILURE && result->os_error == ECHILD);
    assert(result->kind == OPAL_ISOLATED_NO_PACKET && !result->bytes && !result->size);
    opal_isolated_release(job);
    opal_isolated_pool_drop(pool);
}

static void reap_from_diagnostic(void *context, const uint8_t *bytes, size_t size) {
    int fd = *(int *)context, status;
    assert(size == 1 && bytes[0] == 'r');
    assert(send(fd, "!", 1, MSG_NOSIGNAL) == 1);
    assert(waitpid(-1, &status, 0) > 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void reap_rechecked_after_diagnostic(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 64, 10);
    uint8_t *input;
    OpalIsolated *job = reserve(pool, REAP_DURING_DIAGNOSTIC, 0, 0, &input);
    opal_isolated_launch(job, image);
    assert(!opal_isolated_step(job, 0, NULL, NULL));
    struct pollfd ready = {opal_isolated_interest(job).diagnostics, POLLIN, 0};
    assert(poll(&ready, 1, 3000) == 1);
    opal_isolated_cancel(job, 0);
    unsigned before = kill_calls;
    bool done = opal_isolated_step(job, 10, reap_from_diagnostic, &ready.fd);
    assert(kill_calls == before && done);
    const OpalIsolatedOutcome *result = opal_isolated_outcome(job);
    assert(result->status == OPAL_ISOLATED_COMMUNICATION_FAILURE && result->os_error == ECHILD);
    assert(result->cancelled && !result->terminated && result->unknown_outcome);
    opal_isolated_release(job);
    opal_isolated_pool_drop(pool);
}

static void typed_failures(const char *image) {
    OpalIsolatedPool *pool = opal_isolated_pool_new(1, 128, 10);
    uint8_t *input;
    OpalIsolated *job = reserve(pool, 1, 0, 0, &input);
    opal_isolated_launch(job, "/no-such-isolated-worker");
    const OpalIsolatedOutcome *result = finish(job, 0);
    assert(result->status == OPAL_ISOLATED_LAUNCH_FAILURE && result->os_error == ENOENT);
    assert(!result->unknown_outcome);
    opal_isolated_release(job);
    const OpalIsolatedStatus expected[] = {OPAL_ISOLATED_TRANSFER_FAILURE, OPAL_ISOLATED_COMMUNICATION_FAILURE,
                                         OPAL_ISOLATED_TRANSFER_FAILURE, OPAL_ISOLATED_COMMUNICATION_FAILURE};
    for (uint32_t entry = 5; entry <= 8; ++entry) {
        job = reserve(pool, entry, 0, 0, &input);
        opal_isolated_launch(job, image);
        result = finish(job, 0);
        assert(result->status == expected[entry - 5] && result->unknown_outcome);
        opal_isolated_release(job);
    }
    opal_isolated_pool_drop(pool);
}

int main(int argc, char **argv) {
    if (opal_isolated_child_requested(argc, argv)) return opal_isolated_child_main(dispatch);
    assert(opal_isolated_child_main(dispatch) != 0); /* No unauthenticated dispatch. */
    if (argc == 2 && !strcmp(argv[1], "incomplete-eof")) incomplete_eof_stops_and_reaps(argv[0]);
    else if (argc == 2 && !strcmp(argv[1], "eof-before-reap")) incomplete_eof_before_reap_preserves_exit(argv[0]);
    else if (argc == 2 && !strcmp(argv[1], "malformed-then-exit")) malformed_reply_stop_preserves_exit(argv[0]);
    else if (argc == 2 && !strcmp(argv[1], "trailing-byte")) trailing_application_error_is_not_a_packet(argv[0]);
    else if (argc == 2 && !strcmp(argv[1], "changed-sigchld")) changed_sigchld_policy_prevents_escalation(argv[0]);
    else if (argc == 2 && !strcmp(argv[1], "lost-reap")) lost_reap_prevents_packet_adoption(argv[0]);
    else if (argc == 2 && !strcmp(argv[1], "callback-reap")) reap_rechecked_after_diagnostic(argv[0]);
    else {
        assert(argc == 1);
        admission_and_transfer(argv[0]);
        cancel_and_join(argv[0]);
        typed_failures(argv[0]);
        incomplete_eof_stops_and_reaps(argv[0]);
        incomplete_eof_before_reap_preserves_exit(argv[0]);
        malformed_reply_stop_preserves_exit(argv[0]);
        trailing_application_error_is_not_a_packet(argv[0]);
        changed_sigchld_policy_prevents_escalation(argv[0]);
        lost_reap_prevents_packet_adoption(argv[0]);
        reap_rechecked_after_diagnostic(argv[0]);
    }
    assert(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    return 0;
}
