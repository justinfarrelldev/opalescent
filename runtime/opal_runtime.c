/*
 * opal_runtime.c - Aggregator for the Opalescent C runtime.
 *
 * This file serves as a thin aggregator that includes all runtime headers.
 * Each .c file in the runtime compiles independently and is linked together
 * by the Rust build system (see src/compiler.rs).
 *
 * The Rust side concatenates all .c files into a single temporary file for
 * compilation, so this aggregator is primarily for documentation and to
 * ensure the runtime can be compiled as a single unit if needed.
 */

#include "opal_portability.h"
#include "opal_runtime.h"
#include "opal_rc.h"
#include <time.h>

#if OPAL_WINDOWS
#  include <windows.h>
#endif

/* The embedded amalgamation omits the public runtime header. */
#ifndef OPAL_PARSE_RESULT_I64_DEFINED
typedef struct { int64_t value; const char *error; } ParseResultI64;
#define OPAL_PARSE_RESULT_I64_DEFINED 1
#endif

/* Civil time is a wall-clock reading, never a timer or deadline source.
 * The platform handles the system zone, including historical DST rules. */
ParseResultI64 local_civil_seconds(void) {
    const ParseResultI64 unavailable = {0, "CivilTimeUnavailableError"};
    time_t instant = time(NULL);
    if (instant == (time_t)-1) return unavailable;
    struct tm local;
#if OPAL_WINDOWS
    if (localtime_s(&local, &instant) != 0) return unavailable;
#else
    if (!localtime_r(&instant, &local)) return unavailable;
#endif
    /* A leap second still belongs to the current civil minute. */
    int seconds = local.tm_sec < 60 ? local.tm_sec : 59;
    ParseResultI64 result = {3600 * local.tm_hour + 60 * local.tm_min + seconds, NULL};
    return result;
}

void opal_runtime_init(void) {
#if OPAL_WINDOWS
    SetConsoleOutputCP(65001);  /* CP_UTF8 */
    SetConsoleCP(65001);
#endif
}
