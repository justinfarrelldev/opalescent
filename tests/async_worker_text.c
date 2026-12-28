/* Appended only to the generated probe's runtime TU. Advance the worker's
 * clock inside a selected scan; keep the scheduler clock frozen until the
 * worker confirms it observed the deadline and unwound. */
#include <assert.h>
#include <stdarg.h>
#include "async_rc_audit.c"

static enum { COMPARE, MEASURE, FILL } probe;
static atomic_bool unwound;
static OPAL_THREAD_LOCAL bool expired;
static OPAL_THREAD_LOCAL unsigned chunks;
static OPAL_THREAD_LOCAL size_t input_owners;
static OPAL_THREAD_LOCAL int32_t (*worker_poll)(void);

int __real_main(int, char **);
int __real_clock_gettime(clockid_t, struct timespec *);
int32_t __real_opal_async_take_helper_stop(void);
/* Keep absent adapters linkable so bypassing the scan fails in the worker. */
int32_t __real_opal_std_string_compare_chunked(const char *, const char *, int32_t (*)(void)) __attribute__((weak));
char *__real_opal_std_string_interpolate_chunked(const char *, int32_t (*)(void), ...) __attribute__((weak));

int __wrap_main(int argc, char **argv) {
    assert(argc == 2);
    if (!strcmp(argv[1], "compare")) probe = COMPARE;
    else if (!strcmp(argv[1], "measure")) probe = MEASURE;
    else {
        assert(!strcmp(argv[1], "fill"));
        probe = FILL;
    }
    return __real_main(argc, argv);
}

int __wrap_clock_gettime(clockid_t clock, struct timespec *sample) {
    if (clock != CLOCK_MONOTONIC) return __real_clock_gettime(clock, sample);
    if (atomic_load(&unwound)) {
        int status = __real_clock_gettime(clock, sample);
        if (!status) sample->tv_sec += 2; /* Allow the owner to drain its timers. */
        return status;
    }
    int64_t ms = expired ? opal_active_work->expires_at : 1000;
    *sample = (struct timespec){.tv_sec = ms / 1000, .tv_nsec = (ms % 1000) * 1000000};
    return 0;
}

static size_t live_strings(void) {
    return opal_rc_debug_counters[OPAL_RC_DEBUG_COUNTER_STRINGS].live_count;
}

static int32_t text_checkpoint(void) {
    const bool filling = live_strings() > input_owners;
    if (filling == (probe == FILL) && ++chunks == 4) {
        assert(opal_active_work && opal_active_work->expires_at > 1000 && !opal_work_stopping());
        expired = true;
        assert(worker_poll());
        assert(!OPAL_WORK_STOP_GET(&opal_active_work->stop));
        return 1;
    }
    return worker_poll();
}

static void begin_scan(int32_t (*poll)(void)) {
    assert(opal_active_work && !opal_running_queue && !expired && !chunks);
    worker_poll = poll;
    input_owners = live_strings();
    assert(input_owners >= 2);
}

int32_t __wrap_opal_std_string_compare_chunked(const char *left, const char *right, int32_t (*poll)(void)) {
    assert(probe == COMPARE && __real_opal_std_string_compare_chunked);
    begin_scan(poll);
    return __real_opal_std_string_compare_chunked(left, right, text_checkpoint);
}

char *__wrap_opal_std_string_interpolate_chunked(const char *format, int32_t (*poll)(void), ...) {
    assert(__real_opal_std_string_interpolate_chunked);
    va_list args;
    va_start(args, poll);
    const char *text = va_arg(args, const char *);
    if (!strcmp(format, "%s%s")) {
        const char *copy = va_arg(args, const char *);
        va_end(args);
        return __real_opal_std_string_interpolate_chunked(format, poll, text, copy);
    }
    va_end(args);
    assert(probe != COMPARE && !strcmp(format, "%s | %%"));
    begin_scan(poll);
    char *result = __real_opal_std_string_interpolate_chunked(format, text_checkpoint, text);
    assert(!result && live_strings() == input_owners); /* A partial fill is never published. */
    return result;
}

int32_t __wrap_opal_async_take_helper_stop(void) {
    int32_t stopped = __real_opal_async_take_helper_stop();
    if (opal_active_work) {
        assert(stopped && expired && chunks == 4 && !live_strings());
        assert(!OPAL_WORK_STOP_GET(&opal_active_work->stop));
        assert(!atomic_exchange(&unwound, true));
    }
    return stopped;
}

__attribute__((destructor)) static void verify_text_stop(void) {
    assert(atomic_load(&unwound) && !opal_cpu_pool.width);
    fputs("worker text scan unwound\n", stderr);
}
