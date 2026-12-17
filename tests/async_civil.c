/* Test the host's time-zone conversion, never a hard-coded UTC offset. */
#define _GNU_SOURCE
#include <assert.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "../runtime/opal_runtime.h"

static time_t instant;
time_t __wrap_time(time_t *out) {
    if (out) *out = instant;
    return instant;
}
static void check(time_t utc, int64_t expected) {
    instant = utc;
    ParseResultI64 now = local_civil_seconds();
    assert(!now.error && now.value == expected);
}
int main(void) {
    assert(!setenv("TZ", "EST5EDT,M3.2.0/2,M11.1.0/2", 1));
    tzset();
    check(1710053999, 7199); /* Spring: 01:59:59 -> 03:00:00 */
    check(1710054000, 10800);
    check(1730613599, 7199); /* Autumn: 01:59:59 -> 01:00:00 */
    check(1730613600, 3600);
    assert(!setenv("TZ", "UTC0", 1));
    tzset();
    check(0, 0);
    check(86399, 86399);
    instant = (time_t)-1;
    ParseResultI64 now = local_civil_seconds();
    assert(now.error && !strcmp(now.error, "CivilTimeUnavailableError"));
}
