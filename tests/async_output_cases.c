/* Include after the compiler's runtime amalgamation. Each entry point is
 * linked and executed separately, so descriptors, threads, signal masks,
 * sanitizer reports and process-global runtime state never cross cases. */
#define main test_output
#include "async_output.c"
#undef main

#define sink partial_sink
#define main test_output_partial
#include "async_output_partial.c"
#undef main
#undef sink

#define q cancel_queue
#define main test_output_cancel
#include "async_output_cancel.c"
#undef main
#undef q

#define main test_diagnostic
#include "async_diagnostic.c"
#undef main

#define main test_ready
#include "async_ready.c"
#undef main

#define main test_registration_drop
#include "async_registration_drop.c"
#undef main

#define main test_worker_signals
#include "async_worker_signals.c"
#undef main
