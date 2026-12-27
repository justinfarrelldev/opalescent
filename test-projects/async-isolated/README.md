# Supervised isolated calls

Run `opal run test-projects/async-isolated/src/main.op` for `value 42` and
`opal test --root test-projects/async-isolated` for cold argument capture,
application errors and independent cancellation. No external service or device
is required.

This fixture requires compiler lowering and runtime registration for `isolated`.
The host supervisor has separate deterministic C probes while that integration
is pending.
