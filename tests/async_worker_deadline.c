/* Linked only into the generated deadline probe. A TimeoutError alone
 * could mean the worker never started. Require a poll in the imported
 * inner loop with live managed operands, then a real unwound thunk. */
#include <assert.h>
#include <stdatomic.h>
static atomic_int observed_unwind;
static OPAL_THREAD_LOCAL unsigned polls;
int32_t __real_opal_async_helper_poll(void);
int32_t __real_opal_async_take_helper_stop(void);

int32_t __wrap_opal_async_helper_poll(void) {
    if (opal_active_work) {
        assert(!opal_running_queue && opal_current_task);
        assert(opal_runtime_live_heap_bytes());
        ++polls;
#ifdef OPAL_HOLD_PARSER
        /* The fifth check is inside the scan, not a generated function
         * prologue. Hold there until the real enclosing deadline expires. */
        if (polls == 5) while (!opal_work_stopping()) {}
#endif
    }
    return __real_opal_async_helper_poll();
}

int32_t __wrap_opal_async_take_helper_stop(void) {
    int32_t stopped = __real_opal_async_take_helper_stop();
    if (opal_active_work) {
        assert(stopped && polls > 4);
        assert(!atomic_exchange(&observed_unwind, 1));
    }
    return stopped;
}

__attribute__((destructor)) static void verify_worker_unwind(void) {
    assert(atomic_load(&observed_unwind) && !opal_cpu_pool.width);
}
