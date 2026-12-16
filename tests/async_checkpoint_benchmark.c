/* Measure a CPU loop with a live inherited deadline. Keep the timer reads in
 * the real executor. Measure adjacent gaps in a separate pass so sampling
 * overhead does not enter the throughput result. Linux host probe only. */
#define _GNU_SOURCE
#include <assert.h>
#include <inttypes.h>
#include <time.h>
#include "../runtime/opal_async.c"

static uint64_t nanoseconds(void) {
    struct timespec value;
    if (clock_gettime(CLOCK_MONOTONIC, &value)) abort();
    return (uint64_t)value.tv_sec * UINT64_C(1000000000) + (uint64_t)value.tv_nsec;
}

/* Separate generated modules cannot inline the runtime check. */
#if STRIDE
static int32_t (*volatile check)(void) = opal_async_loop_stop;
#endif
static uint64_t longest, overshoot;

__attribute__((noinline)) uint64_t work(uint64_t iterations) {
    uint64_t value = 1;
    for (uint64_t i = 0; i < iterations; ++i) {
#if STRIDE
        if ((i + 1) % STRIDE == 0 && check()) break;
#endif
        value = value * UINT64_C(6364136223846793005) + 1;
    }
    return value;
}

#if STRIDE
static uint64_t previous;
static int32_t sample(void) {
    uint64_t now = nanoseconds();
    if (previous && now - previous > longest) longest = now - previous;
    previous = now;
    return opal_async_loop_stop();
}

/* Expire at the first backedge. Check the very same loop used for throughput
 * rather than a separate model of the batching arithmetic. */
static int32_t expire(void *frame) {
    (void)frame;
    assert(!opal_async_loop_stop());
    ++opal_running_queue->virtual_ms;
    uint64_t value = work(STRIDE + 1);
    assert(opal_async_cancel_requested());
    uint64_t expected = 1;
    while (expected != value && overshoot <= STRIDE) {
        expected = expected * UINT64_C(6364136223846793005) + 1;
        ++overshoot;
    }
    return OPAL_ASYNC_CANCELLED;
}
#endif

static const uint64_t iterations = 8000000;
static uint64_t elapsed, checksum;
static int32_t measure(void *frame) {
    (void)frame;
    uint64_t start = nanoseconds();
    checksum = work(iterations);
    elapsed = nanoseconds() - start;
#if STRIDE
    check = sample;
    volatile uint64_t result = work(4096 * STRIDE);
    (void)result;
    check = opal_async_loop_stop;
#endif
    return OPAL_ASYNC_DONE;
}

static void unused(void *packet) { (void)packet; abort(); }

int main(int argc, char **argv) {
    assert(argc == 2);
    OpalAsyncTask *timed = opal_async_timeout(opal_async_new(1, measure), INT32_MAX, 0,
                                             offsetof(OpalAsyncVoidResult, error), 0, unused);
    opal_async_run(timed);
    assert(!((OpalAsyncVoidResult *)opal_async_take(timed))->error);
    opal_async_release(timed);
#if STRIDE
    OpalAsyncTask *job = opal_async_new(1, expire);
    OpalAsyncTask *wrapper = opal_async_timeout(job, 1, 0, offsetof(OpalAsyncVoidResult, error), 0, unused);
    opal_async_run_virtual(wrapper);
    OpalAsyncVoidResult *packet = opal_async_take(wrapper);
    assert(!strcmp(packet->error, "TimeoutError"));
    opal_async_release(wrapper);
#endif
    printf("%d,%s,%" PRIu64 ",%" PRIu64 ",%" PRIu64 ",%" PRIu64 "\n", STRIDE, argv[1],
           iterations * UINT64_C(1000000000) / elapsed, longest, overshoot, checksum);
}
