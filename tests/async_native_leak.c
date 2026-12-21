/* Included only by the negative harness. Change the scheduler action, not
 * ownership metadata, to simulate a broken resumer returning too early. */
#include <assert.h>
static OpalAsyncResume original_resume;

static int32_t leave_registration(void *frame) {
    opal_async_arm(opal_running_queue, opal_async_owner(frame));
    return OPAL_ASYNC_DONE;
}

static int32_t leave_child(void *frame) {
    OpalAsyncTask *root = opal_async_owner(frame);
    root->resume = original_resume;
    int32_t action = original_resume(frame);
    assert(action == OPAL_ASYNC_WAIT && root->child && root->first_child != root->child);
    if (getenv("OPAL_TEST_LEAK_CHILD")) return OPAL_ASYNC_DONE;
    if (getenv("OPAL_TEST_LEAK_QUEUE")) {
        /* Leave a valid ticket and its owner behind after a normal root
         * completion, without corrupting the real timer's slot. */
        OpalAsyncTask *orphan = opal_async_yield_now();
        orphan->state = OPAL_RUNNING;
        orphan->wait_site = root->wait_site;
        opal_async_arm(opal_running_queue, orphan);
    } else {
        root->child->resume = leave_registration;
    }
    return action;
}

void __wrap_opal_async_run_virtual(OpalAsyncTask *root) {
    original_resume = root->resume;
    root->resume = leave_child;
    opal_async_run_virtual(root);
}
