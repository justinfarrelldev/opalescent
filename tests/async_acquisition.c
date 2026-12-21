/* Link with real lowered `using` consumers. Inject a parent stop while the
 * provider is running, at delivery, or inside the registered close itself. */
#include <assert.h>

extern OpalAsyncTask *use_immediate(void *(*open)(void));
extern OpalAsyncTask *use_source(OpalAsyncTask *(*open)(void));
extern OpalAsyncTask *use_session(OpalAsyncTask *(*open)(void));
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

/* No terminal I/O. Use a known address as the synthetic session identity. */
void *__wrap___opal_using_cleanup_terminal_session_close_sync(void *handle) {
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
    return acquired;
}

static void exercise_infallible(void) {
    fail_open = fail_close = 0;
    for (int stop = 0; stop <= 1; ++stop) {
        stop_point = stop ? DURING_CLOSE : NO_STOP;
        closes = visits = 0;
        OpalAsyncTask *root = use_immediate(open_immediate);
        opal_async_run_virtual(root);
        assert(!visits && closes == 1 && !acquired && !root->shield_depth);
        assert(root->cancelled == stop && !root->result && !root->suppressed);
        opal_async_release(root);
        ++decisions;
    }
}

int __wrap_main(void) {
    opal_runtime_init();
    for (fail_close = 0; fail_close <= 1; ++fail_close) exercise_delivery();
    exercise_infallible();
    opal_rc_release_module_roots();
    printf("%d acquisition decisions\n", decisions);
    return 0;
}
