/* Only standalone scheduler fixtures without special flags or wrappers.
 * Each entry is still linked separately and run in a fresh process. */
#define main test_group
#include "async_group.c"
#undef main

#define main test_group_acquire
#define drive acquire_drive
#include "async_group_acquire.c"
#undef drive
#undef main

#define main test_group_failure
#define Root FailureRoot
#define drive failure_drive
#define dispose failure_dispose
#include "async_group_failure.c"
#undef dispose
#undef drive
#undef Root
#undef main

#define main test_group_scope
#define work scope_work
#define drive scope_drive
#define dispose scope_dispose
#include "async_group_scope.c"
#undef dispose
#undef drive
#undef work
#undef main

#define main test_channel
#define peak channel_peak
#include "async_channel.c"
#undef peak
#undef main

#define main test_channel_deadline
#define disposed deadline_disposed
#define message deadline_message
#define dispose deadline_dispose
#include "async_channel_deadline.c"
#undef dispose
#undef message
#undef disposed
#undef main

#define main test_registrations
#include "async_registrations.c"
#undef main

#define main test_timers
#include "async_timers.c"
#undef main

#define main test_timer_cancel
#include "async_timer_cancel.c"
#undef main

#define main test_scope
#include "async_scope.c"
#undef main
