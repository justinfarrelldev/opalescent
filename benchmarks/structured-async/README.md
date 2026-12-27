# Structured async: Go and Opalescent on one CPU

This is the local scheduler/channel slice of the [structured-async cost proposal](../../docs/design/language-proposals/structured-async/proposal.md#costs-to-measure). It executes ordinary compiled programs, not a scheduler fixture or a simulation.

## Run offline

From the repository root on Linux, use an existing native `opalescent` executable, a local Go toolchain, `cc`, Python 3.11+, and GNU `timeout`. If needed, build the compiler with `cargo build --locked --offline` using the repository's LLVM 14 setup and local Cargo cache. No part of this comparison installs tools or downloads dependencies. In the async-grace shared worktree, wrap builds and tests with the review lock as shown; elsewhere, omit the `bash "$r/serial"` prefix:

```sh
export GOMAXPROCS=1
r="$HOME/.cache/opalescent-async/review"
bash "$r/serial" python3 -B scripts/async_compare.py \
  --opal target/debug/opalescent > "${TMPDIR:-/tmp}/async-comparison.json"
```

The driver uses a private temporary directory for the copied Opalescent project and all executables. Go builds only the included source and the standard library, with toolchain auto-download and module resolution disabled. The harness builds each workload and the small C resource observer once, then measures only the workload executables. Optional `--iterations` (default 100,000, range 1–1,000,000) sets the units of work per process. `--samples` (default 7, range 1–1,000) sets measured repetitions per workload and language. Use `--iterations 7 --samples 1` for a fast parity check. Both builds have time limits; each workload process has a 10-second limit, and the measurement phase has a 120-second budget. A timeout, incorrect result, diagnostic on stderr, or nonzero exit fails the run without publishing comparison JSON.

The native correctness cases live in [`test-projects/async-benchmark`](../../test-projects/async-benchmark/); the driver checks both compiled executables independently against the same closed-form checksum before it accepts any sample. To run the correctness and harness tests:

```sh
bash "$r/serial" timeout 95 target/debug/opalescent test --root test-projects/async-benchmark --jobs 1
bash "$r/serial" python3 -B -m unittest discover -s tests -p async_compare_test.py
```

## Equal work, idiomatic primitives

| Workload | Unit | Opalescent | Go | Checksum for `n` units |
|---|---|---|---|---|
| `direct-await` | child | Directly await an async child that calls `yield_now()` once | Synchronously call a function that calls `runtime.Gosched()` once | `n(n+1)/2` |
| `start-join` | pair | Start two yielding children, then await both in submission order | Launch two yielding goroutines with one buffered result slot each, then receive both in submission order | `n(3n+2)` |
| `bounded-channel` | message | One producer sends `int64` values through a capacity-one channel; consumer drains to close, then joins | One goroutine sends `int64` values through a capacity-one channel; consumer drains to close, then waits for the producer | `n(n+1)(2n+1)/6` |

Child results and messages are generated from their input index; all are consumed. `start-join` weights the two result positions differently. The channel implementations check FIFO order and total count in addition to computing the checksum. Each process writes one result line, including the requested count. Go has no direct await/cold promise; the direct case compares an explicit single-scheduler yield and return, not equivalent promise machinery. In the other cases, bookkeeping and cleanup costs of each language's corresponding primitives are part of the comparison.

## Reading the report

- All measured processes inherit one allowed logical CPU selected by affinity, with `GOMAXPROCS=1`. In each workload, two warm-ups per language are validated and discarded, and language order alternates between pairs. Use an otherwise idle host; pinning is not CPU isolation.
- Timing is wall-clock time from launching a fresh executable through reaping it, including startup, validation inside the workload, one stdout line, and shutdown. `units_per_second_at_p50` is the number of units divided by the median-ranked process wall time. Do not compare units across workloads. `wall_p99_ns` and `wall_p999_ns` are process/batch latencies, not per-operation latencies. The driver uses nearest ranks and leaves those fields null below 100 and 1,000 samples respectively.
- CPU time and Linux `wait4` peak RSS (KiB) are per invocation; the summary gives the maximum peak RSS over measured samples. The small native observer starts and reaps each workload so the Python controller's high-water mark does not set the RSS floor. Linux can still include the child's pre-exec footprint from the observer. RSS includes resident runtime/allocator pages and is not an allocation count. Raw samples and toolchain/host metadata are in the JSON.
- Go uses its normal optimized `go build`; Opalescent uses the ordinary `opal build` pipeline. That CLI currently does not expose a release-project profile. Building the Rust compiler itself with `--release` does not change the profile of the generated program. This is a default-production baseline, not an optimized release-vs-release claim.

## Example baseline

One run at 100,000 units and seven measured samples per language/workload: Ryzen 7 7840HS, Linux 6.18.58.1 under WSL2, logical CPU 0, Go 1.21.5, Opalescent compiler from `9d615489` (binary SHA-256 prefix `2b6ab8072daf`). All outputs matched the expected checksums.

| Workload | Opal p50 (ms) | Go p50 (ms) | Opal peak RSS (KiB) | Go peak RSS (KiB) |
|---|---:|---:|---:|---:|
| Direct await | 29.36 | 4.28 | 2,008 | 1,532 |
| Start/join | 64.67 | 48.77 | 2,152 | 6,396 |
| Bounded channel | 61.50 | 7.62 | 2,168 | 1,532 |

Go was faster in all three cases on this host; Opalescent recorded lower peak RSS for start/join. These are observed process peaks, not isolated heap sizes. No tail percentiles are claimed from seven samples.

Not covered: allocations, in-process latency, one-to-all-core scaling, 100,000 parked timers, deep-tree cancellation, skewed worker jobs/shared inputs, or mixed HTTP/database traffic and slow consumers. These results do not establish performance parity for the full proposal.
