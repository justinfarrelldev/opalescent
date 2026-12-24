/* A successful acquisition returns an unattached manager. Only generated
 * registration attaches it; late success can therefore retire synchronously. */
#define _GNU_SOURCE
#include <assert.h>
#include "async_scheduler_fixture.h"

typedef struct { OpalAsyncTask *pending; int phase; } Root;
static int32_t drive(void *data) {
    Root *root = data;
    if (!root->phase) {
        opal_async_drop_cold(opal_std_group_acquire(2));
        root->pending = opal_std_group_acquire(0);
    } else {
        if (root->phase == 5) {
            assert(root->pending->cancelled && !opal_current_task->first_child);
            opal_async_release(root->pending);
            return OPAL_ASYNC_DONE;
        }
        OpalAsyncVoidResult *packet = opal_async_take(root->pending);
        OpalAsyncTask *manager = packet->value;
        const char *error = packet->error;
        opal_async_release(root->pending);
        assert(!opal_current_task->first_child);
        switch (root->phase) {
            case 1:
                assert(!manager && !strcmp(error, "InvalidConcurrencyLimitError"));
                root->pending = opal_std_group_acquire(1);
                break;
            case 2:
                assert(manager && !error && manager->state == OPAL_COLD);
                opal_async_drop_cold(manager);
                root->pending = opal_std_group_acquire(2);
                break;
            case 3:
                assert(manager && !error && manager->state == OPAL_COLD);
                opal_std_group_register(manager);
                assert(manager->owner == opal_current_task);
                root->pending = opal_std_group_close(manager, 0);
                break;
            default:
                assert(!manager && !error);
                root->pending = opal_std_group_close(opal_std_group_open(1), 1);
                break;
        }
    }
    ++root->phase;
    opal_async_wait(data, root->pending);
    return OPAL_ASYNC_WAIT;
}
int main(void) {
    OpalAsyncTask *root = opal_async_new(sizeof(Root), drive);
    opal_async_run_virtual(root);
    opal_async_release(root);
    return 0;
}
