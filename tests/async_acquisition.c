/* Linked with the real lowered use_source function. Inject a stop between
 * producer publication and observation, not inside the close adapter. */
#include <assert.h>

extern OpalAsyncTask *use_source(OpalAsyncTask *(*open)(void));
static int fail_open, stop_at_delivery, visits, closes;
static void *acquired;

static int32_t produce_source(void *frame) {
    FsHandleResult *packet = frame;
    if (fail_open) {
        /* Deliberately not a handle. A failed open owns only the sentinel. */
        packet->value = &visits;
        packet->error = OPAL_ALLOCATION_FAILURE_ERROR;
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

int __wrap_main(void) {
    opal_runtime_init();
    for (fail_open = 0; fail_open <= 1; ++fail_open) {
        for (stop_at_delivery = 0; stop_at_delivery <= 1; ++stop_at_delivery) {
            visits = closes = 0;
            OpalAsyncTask *root = use_source(open_source);
            opal_async_run_virtual(root);
            assert(visits == 1 && closes == !fail_open && !acquired);
            assert(root->cancelled == stop_at_delivery);
            if (stop_at_delivery) {
                assert(!root->result);
                assert((root->suppressed ? root->suppressed->count : 0) == (size_t)fail_open);
            } else {
                /* Fallible void still carries a leading success placeholder. */
                const char *error = ((FsHandleResult *)opal_async_take(root))->error;
                assert((error != NULL) == fail_open);
                if (error) opal_string_release((char *)error);
            }
            opal_async_release(root);
        }
    }
    opal_rc_release_module_roots();
    puts("four acquisition decisions");
    return 0;
}
