/* Shared instrumentation, independent processes. Include only cases with
 * identical scheduler settings and no per-case runtime overrides. */
#define main test_scheduler
#include "async_scheduler.c"
#undef main

#define main test_start
#define step start_step
#define trace start_trace
#include "async_start.c"
#undef trace
#undef step
#undef main

#define main test_deadline
#include "async_deadline.c"
#undef main

#define main test_barrier
#include "async_barrier.c"
#undef main

#define main test_shield
#define Owner ShieldOwner
#define unexpected shield_unexpected
#include "async_shield.c"
#undef unexpected
#undef Owner
#undef main

#define main test_each
#define Parent EachParent
#define dispose each_dispose
#define make each_make
#define dropped each_dropped
#define prepare each_prepare
#include "async_each.c"
#undef prepare
#undef dropped
#undef make
#undef dispose
#undef Parent
#undef main
