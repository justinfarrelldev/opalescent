/* A slow reader may miss turns but cannot see a torn inventory. */
#define _GNU_SOURCE
#include <assert.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include "async_scheduler_fixture.h"

enum { turns = 50000 };
static OpalAsyncWatchdog *monitor;
static atomic_int observed_first;

static void *read_turns(void *unused) {
    (void)unused;
    char report[OPAL_WATCHDOG_BYTES];
    uint64_t last = 0;
    while (last != turns) {
        if (!opal_async_watchdog_read(monitor, report, sizeof(report))) {
            assert(!strncmp(report, "[stale] ", 8));
            continue;
        }
        uint64_t turn, progress;
        assert(sscanf(report, "turn=%" SCNu64, &turn) == 1);
        const char *value = strstr(report, "progress=");
        assert(value && sscanf(value, "progress=%" SCNu64, &progress) == 1);
        assert(turn == progress && turn > last && turn <= turns);
        if (!last) {
            assert(turn == 1);
            atomic_store(&observed_first, 1);
        }
        last = turn;
    }
    return NULL;
}

int main(void) {
    monitor = opal_async_watchdog_new();
    assert(monitor);
    opal_async_set_watchdog(monitor);
    char empty[OPAL_WATCHDOG_BYTES];
    assert(!opal_async_watchdog_read(monitor, empty, sizeof(empty)));
    assert(!strcmp(empty, "[stale] "));
    pthread_t reader;
    assert(!pthread_create(&reader, NULL, read_turns, NULL));
    OpalAsyncQueue queue = {0};
    OpalAsyncTask task = { .diagnostic_id = 1, .state = OPAL_RUNNING };
    for (int i = 1; i <= turns; ++i) {
        task.last_turn = ++queue.turns;
        opal_watchdog_publish(&queue, &task);
        if (i == 1) while (!atomic_load(&observed_first)) sched_yield();
    }
    opal_async_set_watchdog(NULL);
    assert(!pthread_join(reader, NULL));
    opal_async_watchdog_free(monitor);
    puts("watchdog: synchronized first turn and verified final turn 50000");
    return 0;
}
