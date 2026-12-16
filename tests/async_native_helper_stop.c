/* Included only by the native ownership harness. In virtual time, advance
 * precisely at the first loop header after both parameter sets are live. */
#include <assert.h>
static unsigned helper_checks;
static unsigned helper_stops;
int32_t __wrap_opal_async_helper_poll(void) {
    if (++helper_checks == 3) {
        assert(opal_current_task && opal_current_task->deadline_owner);
        assert(opal_running_queue->virtual_time);
        opal_running_queue->virtual_ms = opal_current_task->expires_at;
    }
    return opal_async_helper_poll();
}
int32_t __wrap_opal_async_take_helper_stop(void) {
    int32_t stopped = opal_async_take_helper_stop();
    if (stopped) ++helper_stops;
    return stopped;
}
__attribute__((destructor)) static void check_unwind(void) {
    assert(helper_checks == 3 && helper_stops == 1);
}
