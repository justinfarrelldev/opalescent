# Supervised isolated calls

Run `opal run test-projects/async-isolated/src/main.op` for `value 42` and
`opal test --root test-projects/async-isolated` for cold argument capture,
application errors, deadline precedence and independent cancellation. No external
service or device is required.

This fixture requires compiler and runtime integration for `isolated`. While that
integration is pending, `bash scripts/async_isolated_test.sh` runs the separate
Linux supervisor probes for launch restrictions, reply framing, stop and reap.
