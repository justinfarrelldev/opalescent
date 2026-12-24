/* Link with real lowered `using` consumers. Inject a parent stop while the
 * provider is running, at delivery, or inside the registered close itself. */
#include <assert.h>

extern OpalAsyncTask *use_immediate(void *(*open)(void));
extern OpalAsyncTask *use_infallible(OpalAsyncTask *(*open)(void));
extern OpalAsyncTask *use_source(OpalAsyncTask *(*open)(void));
extern OpalAsyncTask *use_session(OpalAsyncTask *(*open)(void));
extern OpalAsyncTask *use_with_child(OpalAsyncTask *(*open)(void));
static int fail_open, visits, closes, fail_close, decisions;
static enum { NO_STOP, DURING_OPEN, AT_DELIVERY, DURING_CLOSE } stop_point;
static const char close_failure[] = "TerminalSessionRestoreError";

static char *owned_error(const char *name) {
    size_t bytes = strlen(name) + 1;
    char *copy = opal_string_alloc(bytes);
    assert(copy);
    return memcpy(copy, name, bytes);
}
static void *acquired;

static int32_t produce_source(void *frame) {
    if (stop_point == DURING_OPEN) {
        opal_async_request_stop(opal_current_task->owner);
        assert(opal_async_cancel_requested());
    }
    FsHandleResult *packet = frame;
    if (fail_open) {
        /* Deliberately not a handle. A failed open owns only the sentinel. */
        packet->value = &visits;
        packet->error = owned_error(OPAL_ALLOCATION_FAILURE_ERROR);
    } else if (fail_close) {
        packet->value = acquired = &fail_close;
        packet->error = NULL;
    } else {
        *packet = cancellation_source_new();
        assert(packet->value && !packet->error);
        acquired = packet->value;
    }
    opal_async_publish(frame, packet);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *open_source(void) {
    return opal_async_new(sizeof(FsHandleResult), produce_source);
}

int32_t __wrap_opal_async_child_cancelled(OpalAsyncTask *child) {
    assert(child->result && child->state == OPAL_COMPLETE);
    ++visits;
    if (stop_point == AT_DELIVERY) opal_async_request_stop(opal_current_task);
    return opal_async_child_cancelled(child);
}

static void observe_close(void) {
    if (stop_point == DURING_CLOSE) opal_async_request_stop(opal_current_task);
    assert(opal_current_task->shield_depth && !opal_async_cancel_requested());
    ++closes;
    acquired = NULL;
}

void __wrap___opal_using_cleanup_cancellation_source_drop(void *handle) {
    assert(handle && handle == acquired && !fail_open && closes == 0);
    int reached_body = stop_point == NO_STOP || stop_point == DURING_CLOSE;
    assert(((OpalCancellationSource *)handle)->requested == reached_body);
    observe_close();
    cancellation_source_drop(handle);
}

/* No terminal I/O. Exercise ordinary conditional close on a synthetic
 * synchronous session, independent of scheduler admission. */
extern FsHandleResult use_conditional(void *(*open)(void), _Bool early);
extern FsHandleResult use_guarded(void *(*open)(void), _Bool early);
static int conditional_session, explicit_closes;
static const char *explicit_failure;
static void *open_conditional(void) {
    assert(!acquired);
    return acquired = &conditional_session;
}

FsHandleResult __wrap_terminal_session_close_sync(void *handle) {
    assert(handle == acquired && handle == &conditional_session && !closes);
    ++explicit_closes;
    if (!explicit_failure || !strcmp(explicit_failure, "CloseRestorePending")) {
        ++closes;
        acquired = NULL;
    }
    return (FsHandleResult){NULL, explicit_failure ? owned_error(explicit_failure) : NULL};
}

static void exercise_conditional(void) {
    for (int early = 0; early < 2; ++early) {
        closes = explicit_closes = 0;
        FsHandleResult packet = use_conditional(open_conditional, early);
        assert(!packet.error && closes == 1 && !acquired && explicit_closes == early);
        ++decisions;
    }
    const char *failures[] = {NULL, "CloseRestorePending", "TerminalSessionRestoreError"};
    for (int i = 0; i < 3; ++i) {
        explicit_failure = failures[i];
        for (int early = 0; early < 2; ++early) {
            closes = explicit_closes = 0;
            FsHandleResult packet = use_guarded(open_conditional, early);
            assert(closes == 1 && !acquired && explicit_closes == early);
            if (early && explicit_failure) {
                assert(packet.error && !strcmp(packet.error, explicit_failure));
                opal_string_release((char *)packet.error);
            } else assert(!packet.error);
            ++decisions;
        }
    }
}

/* No terminal I/O. Use a known address as the synthetic session identity. */
void *__wrap___opal_using_cleanup_terminal_session_close_sync(void *handle) {
    if (handle == &conditional_session) {
        assert(handle == acquired && !closes);
        ++closes;
        acquired = NULL;
        return NULL;
    }
    assert(fail_close && handle == &fail_close && handle == acquired && !fail_open && !closes);
    observe_close();
    return owned_error(close_failure);
}

static void exercise_delivery(void) {
    for (fail_open = 0; fail_open <= 1; ++fail_open) {
        for (stop_point = NO_STOP; stop_point <= DURING_CLOSE; ++stop_point) {
            if (fail_open && stop_point == DURING_CLOSE) continue;
            ++decisions;
            visits = closes = 0;
            OpalAsyncTask *root = fail_close ? use_session(open_source) : use_source(open_source);
            const char *expected = fail_open ? OPAL_ALLOCATION_FAILURE_ERROR :
                                   fail_close ? close_failure : NULL;
            opal_async_run_virtual(root);
            assert(visits == 1 && closes == !fail_open && !acquired);
            if (root->shield_depth || root->cancelled != (stop_point != NO_STOP)) {
                fprintf(stderr, "open failure=%d close failure=%d stop=%d shield=%u cancelled=%d\n",
                        fail_open, fail_close, stop_point, root->shield_depth, root->cancelled);
                abort();
            }
            if (stop_point != NO_STOP) {
                assert(!root->result);
                assert((root->suppressed ? root->suppressed->count : 0) == (size_t)(expected != NULL));
                if (expected) {
                    assert(!strcmp(root->suppressed->names[0], expected));
                    assert(root->suppressed->children == (size_t)fail_open);
                }
            } else {
                /* The source stages a managed success across its close. The
                 * session's fallible void has a leading placeholder instead. */
                FsHandleResult *packet = opal_async_take(root);
                const char *error = packet->error;
                if (!error) {
                    assert(!fail_close && !strcmp(packet->value, "ready 42"));
                    opal_string_release(packet->value);
                }
                assert((!error && !expected) || (error && expected && !strcmp(error, expected)));
                if (error) opal_string_release((char *)error);
            }
            opal_async_release(root);
        }
    }
}

static void *open_immediate(void) {
    FsHandleResult source = cancellation_source_new();
    assert(source.value && !source.error);
    acquired = source.value;
    if (stop_point == DURING_OPEN) opal_async_request_stop(opal_current_task);
    return acquired;
}

/* No error sentinel: a late successful delivery has exactly one field. */
static int32_t produce_infallible(void *frame) {
    FsHandleResult source = cancellation_source_new();
    assert(source.value && !source.error);
    acquired = source.value;
    if (stop_point == DURING_OPEN) opal_async_request_stop(opal_current_task->owner);
    memcpy(frame, &acquired, sizeof(acquired));
    opal_async_publish(frame, frame);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *open_infallible(void) {
    return opal_async_new(sizeof(void *), produce_infallible);
}

static void exercise_infallible(void) {
    fail_open = fail_close = 0;
    for (stop_point = NO_STOP; stop_point <= DURING_CLOSE; ++stop_point) {
        closes = visits = 0;
        OpalAsyncTask *root = use_infallible(open_infallible);
        opal_async_run_virtual(root);
        assert(visits == 1 && closes == 1 && !acquired && !root->shield_depth);
        assert(root->cancelled == (stop_point != NO_STOP) && !root->result && !root->suppressed);
        opal_async_release(root);
        ++decisions;
    }
    for (int stop = 0; stop <= 2; ++stop) {
        stop_point = stop == 2 ? DURING_OPEN : stop ? DURING_CLOSE : NO_STOP;
        closes = visits = 0;
        OpalAsyncTask *root = use_immediate(open_immediate);
        opal_async_run_virtual(root);
        assert(!visits && closes == 1 && !acquired && !root->shield_depth);
        assert(root->cancelled == (stop != 0) && !root->result && !root->suppressed);
        opal_async_release(root);
        ++decisions;
    }
}

typedef struct { OpalAsyncTask *consumer; unsigned turn; } Observer;
static int supervised, with_child;
extern int64_t error_suppressed_length(const char *error);
extern FsStringResult error_suppressed_at(const char *error, int64_t index);
static void unexpected_success(void *packet) { (void)packet; abort(); }

/* FIFO: admit the consumer, let it submit its open, let the provider
 * publish, then cancel before the consumer gets its next turn. */
static int32_t observe_session(void *frame) {
    Observer *state = frame;
    switch (state->turn++) {
        case 0:
            state->consumer = with_child ? use_with_child(open_source) : use_session(open_source);
            if (supervised) opal_async_supervise(state->consumer, offsetof(FsHandleResult, error), 1, "start session");
            opal_async_start_owned(state->consumer, unexpected_success);
            return OPAL_ASYNC_YIELD;
        case 1:
            assert(state->consumer->child && !acquired);
            return OPAL_ASYNC_YIELD;
        case 2:
            assert(state->consumer->state == OPAL_READY && acquired && !closes);
            opal_async_request_cancel(state->consumer);
            opal_async_wait(frame, state->consumer);
            return OPAL_ASYNC_WAIT;
        default: {
            assert(closes == 1 && !acquired && visits == 1);
            char *direct = opal_async_cancel_result(state->consumer, supervised ? -1 : (int64_t)offsetof(FsHandleResult, error));
            char *propagated = opal_async_take_supervised();
            char *expected = supervised ? propagated : direct;
            assert(expected && !strcmp(expected, close_failure));
            assert(!(supervised ? direct : propagated));
            assert(error_suppressed_length(expected) == with_child);
            if (with_child) {
                FsStringResult child = error_suppressed_at(expected, 0);
                assert(!child.error && !strcmp(child.value, "invalid digit 'u' in input"));
                opal_string_release(child.value);
            }
            opal_string_release(expected);
            opal_async_release(state->consumer);
            assert(!opal_current_task->suppressed);
            return OPAL_ASYNC_DONE;
        }
    }
}

static void exercise_explicit(void) {
    stop_point = NO_STOP;
    fail_open = 0;
    fail_close = 1;
    for (supervised = 0; supervised <= 1; ++supervised) {
        closes = visits = 0;
        OpalAsyncTask *observer = opal_async_new(sizeof(Observer), observe_session);
        opal_async_run_virtual(observer);
        assert(!observer->suppressed && !observer->result);
        opal_async_release(observer);
        ++decisions;
    }
}

static void exercise_unread_child(void) {
    fail_open = 0;
    fail_close = 1;
    stop_point = AT_DELIVERY;
    closes = visits = 0;
    OpalAsyncTask *root = use_with_child(open_source);
    opal_async_run_virtual(root);
    assert(root->cancelled && !root->result && !root->shield_depth);
    assert(closes == 1 && visits == 1 && !acquired);
    assert(root->suppressed && root->suppressed->count == 2);
    assert(root->suppressed->children == 1);
    assert(!strcmp(root->suppressed->names[0], "invalid digit 'u' in input"));
    assert(!strcmp(root->suppressed->names[1], close_failure));
    opal_async_release(root);
    ++decisions;
}

int __wrap_main(void) {
    opal_runtime_init();
    for (fail_close = 0; fail_close <= 1; ++fail_close) exercise_delivery();
    for (with_child = 0; with_child <= 1; ++with_child) exercise_explicit();
    exercise_unread_child();
    exercise_infallible();
    exercise_conditional();
    opal_rc_release_module_roots();
    printf("%d acquisition decisions\n", decisions);
    return 0;
}
