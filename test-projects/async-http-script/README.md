# Scripted HTTP GET tests

With a non-MSVC toolchain, run `opal test --root test-projects/async-http-script`.
The native worker replays buffered GET responses on the virtual scheduler
without opening a socket. Register expectations with `script_http_get` or
`script_http_failure` before constructing the request. The worker checks exact
URIs in dispatch order.

The scripted HTTP checks are separate from the Linux-only native command
suite. On Windows GNU, the suite registers HTTP replay and non-scripted
teardown checks, but skips `negative/mixed.test.op` because Windows workers
lack TCP scripting. On MSVC, the suite is not registered: the native worker
build passes C sources directly to `link.exe`, which needs compiled objects.

Without a script, each World is released just after its cleanup callback, in
reverse initialization order. Once a transport script is registered or a
scripting error is recorded, all still-live Worlds and the example stay alive
until the worker finishes cleanup and checks both transports. A script first
registered during World cleanup does not bring back a World that was already
released. Scripts copy their inputs; they never borrow fixture values for
later use.

A verification failure is reported even if the test catches a transport error.
If an ordinary failure already exists, it remains primary and both transport
verification messages are retained as secondary failures.
