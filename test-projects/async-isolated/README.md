# Supervised isolated calls

Run `opal run test-projects/async-isolated/src/main.op` for `value 42` and
`opal test --root test-projects/async-isolated` for cold argument capture,
application errors, deadline precedence and independent cancellation. No external
service or device is required.

The child runs a registered synchronous or async call in a separate process.
The tests include owned text and checked errors returned after suspension.
Launch requires Linux with glibc 2.34 or later and exclusive child reaping;
unsupported hosts and checked reload images fail closed.

From the repository root, `bash scripts/async_isolated_test.sh` checks launch
restrictions, reply framing and reaping. `bash scripts/async_process_dispatch.sh`
checks cooperative shutdown from timer and descriptor waits. Finally,
`bash scripts/async_isolated_cleanup_test.sh` forces a blocked child past grace
and checks that the parent observes the timeout only after reap and runs its
own deferred cleanup exactly once.
