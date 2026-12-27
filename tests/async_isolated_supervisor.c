#define _GNU_SOURCE
#include "../runtime/opal_isolated.h"
#include "../runtime/opal_isolated_posix.h"
#include "../runtime/opal_isolated_wire.h"
#include <assert.h>
#include <poll.h>
#include <string.h>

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
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        for (;;) pause();
    case 4:
    case 10:
        assert(opal_isolated_child_diagnostic(child, (const uint8_t *)"r", 1));
        wait_for_stop(child);
        _exit(entry == 4 ? 9 : 0);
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
    const uint32_t abrupt[] = {4, 10};
    for (size_t i = 0; i < sizeof(abrupt) / sizeof(*abrupt); ++i) {
        job = reserve(pool, abrupt[i], 0, 0, &input);
        opal_isolated_launch(job, image);
        wait_started(job);
        opal_isolated_cancel(job, 0);
        result = finish(job, 9);
        assert(result->cancelled && !result->terminated && result->unknown_outcome);
        assert(result->status == OPAL_ISOLATED_UNEXPECTED_EXIT && result->exit_code == (i == 0 ? 9 : 0));
        opal_isolated_release(job);
    }
    opal_isolated_pool_drop(pool);
}

int main(int argc, char **argv) {
    if (opal_isolated_child_requested(argc, argv)) return opal_isolated_child_main(dispatch);
    assert(opal_isolated_child_main(dispatch) != 0); /* No unauthenticated dispatch. */
    admission_and_transfer(argv[0]);
    cancel_and_join(argv[0]);
    typed_failures(argv[0]);
    assert(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    return 0;
}
