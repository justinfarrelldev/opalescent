/* Linked with the real lowered use_source function. Inject a stop between
 * producer publication and observation, not inside the close adapter. */
#include <assert.h>

extern OpalAsyncTask *use_source(OpalAsyncTask *(*open)(void));
extern OpalAsyncTask *use_session(OpalAsyncTask *(*open)(void));
static int fail_open, stop_at_delivery, visits, closes, fail_close;
static const char close_failure[] = "TerminalSessionRestoreError";

static char *owned_error(const char *name) {
    size_t bytes = strlen(name) + 1;
    char *copy = opal_string_alloc(bytes);
    assert(copy);
    return memcpy(copy, name, bytes);
}
static void *acquired;

static int32_t produce_source(void *frame) {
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
    if (stop_at_delivery) opal_async_request_stop(opal_current_task);
    return opal_async_child_cancelled(child);
}

void __wrap___opal_using_cleanup_cancellation_source_drop(void *handle) {
    assert(handle && handle == acquired && !fail_open && closes == 0);
    assert(((OpalCancellationSource *)handle)->requested == !stop_at_delivery);
    ++closes;
    acquired = NULL;
    cancellation_source_drop(handle);
}

/* No terminal I/O. Use a known address as the synthetic session identity. */
void *__wrap___opal_using_cleanup_terminal_session_close_sync(void *handle) {
    assert(fail_close && handle == &fail_close && handle == acquired && !fail_open && !closes);
    ++closes;
    acquired = NULL;
    return owned_error(close_failure);
}

static void exercise_delivery(void) {
    for (fail_open = 0; fail_open <= 1; ++fail_open) {
        for (stop_at_delivery = 0; stop_at_delivery <= 1; ++stop_at_delivery) {
            visits = closes = 0;
            OpalAsyncTask *root = fail_close ? use_session(open_source) : use_source(open_source);
            const char *expected = fail_open ? OPAL_ALLOCATION_FAILURE_ERROR :
                                   fail_close ? close_failure : NULL;
            opal_async_run_virtual(root);
            assert(visits == 1 && closes == !fail_open && !acquired);
            assert(root->cancelled == stop_at_delivery);
            if (stop_at_delivery) {
                assert(!root->result);
                assert((root->suppressed ? root->suppressed->count : 0) == (size_t)(expected != NULL));
                if (expected) {
                    assert(!strcmp(root->suppressed->names[0], expected));
                    assert(root->suppressed->children == (size_t)fail_open);
                }
            } else {
                /* Fallible void still carries a leading success placeholder. */
                const char *error = ((FsHandleResult *)opal_async_take(root))->error;
                assert((!error && !expected) || (error && expected && !strcmp(error, expected)));
                if (error) opal_string_release((char *)error);
            }
            opal_async_release(root);
        }
    }
}

int __wrap_main(void) {
    opal_runtime_init();
    for (fail_close = 0; fail_close <= 1; ++fail_close) exercise_delivery();
    opal_rc_release_module_roots();
    puts("eight acquisition decisions");
    return 0;
}
