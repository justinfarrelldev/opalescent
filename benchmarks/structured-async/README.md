# Structured async: Go and Opalescent on one CPU

This is the local scheduler, timer, cancellation and channel slice of the [structured-async cost proposal](../../docs/design/language-proposals/structured-async/proposal.md#costs-to-measure). It executes ordinary compiled programs, not a scheduler fixture or a simulation.

## Run offline

From the repository root on Linux, use an existing native `opalescent` executable, a local Go 1.19+ toolchain, `cc`, Python 3.11+, and GNU `timeout`. If needed, build the compiler with `cargo build --locked --offline` using the repository's LLVM 14 setup and local Cargo cache. No part of this comparison installs tools or downloads dependencies. In the async-grace shared worktree, wrap builds and tests with the review lock as shown; elsewhere, omit the `bash "$r/serial"` prefix:

```sh
export GOMAXPROCS=1
r="$HOME/.cache/opalescent-async/review"
bash "$r/serial" python3 -B scripts/async_compare.py \
  --opal target/debug/opalescent > "${TMPDIR:-/tmp}/async-comparison.json"
```

The driver uses a private temporary directory for the copied Opalescent project and all executables. Go builds only the included source and the standard library, with toolchain auto-download and module resolution disabled. The harness builds each executable and the small C resource observer once. Optional `--iterations` (default 100,000, range 1–1,000,000) sets the requested units per process. `parked-timers` caps that count at 100,000 and `cancel-tree` caps it at depth 128; the JSON records the actual `iterations` for each workload. `--samples` (default 7, range 1–1,000) sets measured repetitions per workload and language. Use `--iterations 7 --samples 1` for a fast parity check. Builds have time limits; each workload process has a 10-second limit, and the measurement phase has a 120-second budget. A timeout, incorrect result, invalid measurements, diagnostic on stderr, or nonzero exit fails the run without publishing comparison JSON.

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
| `parked-timers` | timer | A task group admits `n` 60 s sleeps, checks the live timer count, waits for a 1 ms probe, then cancels, joins and checks for zero remaining timers | `n` goroutines each register a 60 s timer; after all registrations and a 1 ms probe, broadcast stop, verify each timer stops before expiry, and join | `n` |
| `cancel-tree` | spine level | One recursive spine with a parked sibling at each level and a parked tip; wait for admission, explicitly cancel the root and verify every deferred cleanup ID exactly once | Same shape using nested contexts and goroutines; cancel the root context, join, and verify every deferred cleanup ID exactly once | `(2n+1)(n+1)` |
| `mixed-fairness` | hot message | Two producers share a capacity-one `int64` channel: `n` indexed hot messages and eight timer probes (1 ms waits) | Two goroutines with the same messages, channel capacity and probe waits | `n(n+1)(2n+1)/6 + 36` |

Child results and messages are generated from their input index; all are consumed. `start-join` weights the two result positions differently. The channel implementations check FIFO order and count per producer. The cancellation tree has `2n+1` nodes, including `n+1` parked leaves, and one cancellation per process. The 60 s timers cannot expire in an accepted run. Mixed fairness arms the first probe before starting hot work; both producers then run concurrently. Each process reports the effective unit count and checksum, followed only by the applicable measurements.

Go has no direct await/cold promise; the direct case compares an explicit single-scheduler yield and return, not equivalent promise machinery. The other cases include language-specific bookkeeping and cleanup: for example, the timer case includes one goroutine per Go timer versus runtime task-group members in Opalescent. Snapshot checks are included in Opalescent wall time; Go checks successful timer stops instead of inspecting the scheduler's timer inventory.

## Reading the report

- All measured processes inherit one allowed logical CPU selected by affinity, with `GOMAXPROCS=1`. In each workload, two warm-ups per language are validated and discarded, and language order alternates between pairs. Use an otherwise idle host; pinning is not CPU isolation.
- Wall time runs from launching a fresh executable through reaping it, including startup, validation inside the workload, measurement reporting and shutdown. `units_per_second_at_p50` uses the effective work count divided by the median-ranked process wall time. Do not compare units across workloads. `wall_p99_ns` and `wall_p999_ns` are process/batch latencies, not per-operation latencies. The driver uses nearest ranks and leaves those fields null below 100 and 1,000 samples respectively.
- CPU time and Linux `wait4` peak RSS (KiB) are per invocation; the summary gives the maximum peak RSS over measured samples. The small native observer starts and reaps each workload so the Python controller's high-water mark does not set the RSS floor. Linux can still include the child's pre-exec footprint from the observer. RSS includes resident runtime/allocator pages and is not an allocation count. Raw samples and toolchain/host metadata are in the JSON.
- Mixed-fairness `probe_positions` records how many hot messages the consumer had received when each probe arrived. `probes_before_hot_drain_p50` is the median number of probes with position below the hot-message count. These are work-relative observations, not timestamps or a fairness guarantee. A faster hot producer leaves less time for the same probes, so this count alone does not rank scheduler fairness.
- Go pressure runs report `in_process.workload_ns` and `runtime.ReadMemStats` heap allocation count and allocated byte deltas. The readings bracket the workload and exclude startup and output; the calls themselves are outside `workload_ns` but inside observed process wall time. These are Go heap counters, not live bytes, stack memory or RSS. Opalescent reports `in_process: null`: its public monotonic deadline is opaque and it does not expose comparable allocation deltas through its ordinary language surface. No instrumented runtime is linked.
- Go additionally reports `probe_wait_ns` (the short sleep with the parked cohort), `cancel_to_join_ns` (from the root cancellation request until all descendants have joined), and `probe_delivery_ns` (mixed timer creation through consumer receipt, including the wait and channel delay). In-process summaries use the same nearest ranks and minimum observation counts; mixed probe observations are pooled across measured processes, and probes from the same process are not independent.
- Go uses its normal optimized `go build`; Opalescent uses the ordinary `opal build` pipeline. That CLI currently does not expose a release-project profile. Building the Rust compiler itself with `--release` does not change the profile of the generated program. This is a default-production baseline, not an optimized release-vs-release claim.

## Example baseline

One run at 100,000 units and seven measured samples per language/workload: Ryzen 7 7840HS, Linux 6.18.58.1 under WSL2, logical CPU 0, Go 1.21.5, Opalescent compiler from `9d615489` (binary SHA-256 prefix `2b6ab8072daf`). All outputs matched the expected checksums.

| Workload | Opal p50 (ms) | Go p50 (ms) | Opal peak RSS (KiB) | Go peak RSS (KiB) |
|---|---:|---:|---:|---:|
| Direct await | 29.36 | 4.28 | 2,008 | 1,532 |
| Start/join | 64.67 | 48.77 | 2,152 | 6,396 |
| Bounded channel | 61.50 | 7.62 | 2,168 | 1,532 |

Go was faster in all three cases on this host; Opalescent recorded lower peak RSS for start/join. These are observed process peaks, not isolated heap sizes. No tail percentiles are claimed from seven samples.

A pressure run on the same host and toolchains, with seven measured samples per language and 100,000 requested units, also verified every checksum:

| Workload (actual units) | Opal p50 (ms) | Go p50 (ms) | Opal peak RSS (KiB) | Go peak RSS (KiB) |
|---|---:|---:|---:|---:|
| Parked timers (100,000) | 153.28 | 442.09 | 52,428 | 295,240 |
| Cancel tree (128 levels, 257 nodes) | 1.98 | 1.91 | 3,020 | 2,504 |
| Mixed fairness (100,000 hot messages) | 64.72 | 10.27 | 2,252 | 1,864 |

Opalescent used less RSS and took less wall time for this timer cohort; Go took less wall time in the other two cases. Opalescent delivered eight mixed probes before hot drain at p50, Go seven. These counts describe interleaving, not drain latency or relative scheduler fairness. Go's median cancellation-to-join was 94 µs and median mixed probe delivery was 1.00 ms. These runs do not provide enough observations for p99/p99.9 claims.

Still not covered: comparable Opalescent in-process latency and heap counters, one-to-all-core scaling, skewed worker jobs/shared inputs, or mixed HTTP/database traffic and slow consumers. These results do not establish performance parity for the full proposal.
