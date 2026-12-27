# Async HTTP transport fixtures

With `opal` pointing to the built compiler, use `opal test --root test-projects/async-http --jobs 1` for in-memory checks. From the repository root, `python3 scripts/async_http_offline.py` runs the native scenarios in `async-http-offline`, giving each an open ephemeral loopback listener and verifying zero accepted connections for both buffered and streaming requests.

The separate live loopback check, `python3 scripts/async_http_test.py`, checks response status, bodies, redirects, connection reuse, cancellation and TLS rejection. It requires Python 3.10+, OpenSSL, libcurl 7.84+ with asynchronous DNS, and zlib headers and runtime. `bash scripts/async_http_lifetime.sh` additionally uses a sanitizer-linked fixture with isolated backend scripts and cancellation barriers. No public endpoint is needed.

For manual use against your own test server, run `opal build` and then `./target/program http://127.0.0.1:<port>` from this project. The program prints statuses and byte counts or typed transport errors.

The client admits four exchanges per scheduler, with no waiting queue (`HttpPoolFullError` at saturation). A lane caches at most four connections, and a failed or interrupted transfer retires its cache before releasing the lane. Buffered requests take up to 1 MiB of body data (or the caller's lower limit). The 32 KiB header budget covers interim responses, redirect hops and trailers. The buffered transport deadline is 10 seconds across all hops; a stream times header acquisition and each outstanding pull separately so consumer work does not count against a pull.

GET and HEAD can follow up to five redirects with statuses 301, 302, 303, 307 or 308 and one valid `Location`. A redirect without `Location` is an ordinary response. Redirects cannot use credentials, non-HTTP(S) schemes or downgrade HTTPS to HTTP. POST, PUT and PATCH are not automatically replayed. TLS requires version 1.2 or newer and verifies the certificate and hostname. No origin authorization or cookies are carried into a redirected request.

With zlib available, the client supports one gzip content coding. Body limits apply after decoding; gzip is capped at 16 MiB of encoded input and, for a stream, decoded output. Unknown or stacked codings and incomplete or invalid gzip members fail with `HttpProtocolError`. Response headers describe the original wire representation. A stream hands off at most one 16 KiB chunk per pull; abandoning it joins the producer before making a lane available again.
