# Structured async: cold promises and isolated parallel work

**Status: proposal only.** The syntax, diagnostics and `standard.async` APIs below are not available in the compiler yet. Complete programs include an entry point; smaller examples assume the surrounding async function, imports and application helpers. A signature in a table describes a contract, not a new declaration syntax.

An async call describes work. `start` schedules it in the current scope. `await` obtains its result, starting it first if necessary. `threaded` marks a boundary across which only isolated work can pass. A promise is a single-use obligation to observe an outcome, **not a thread**.

### Console output without blocking the scheduler

Keep `standard.print` and `standard.println` synchronous with their existing names, signatures, formatting and terminal ownership rules. Never redirect them to a lossy diagnostic queue or change their meaning inside async code. Calling either function in an async context is a **compiler error**, not a warning or an implicit rewrite. Resolve the actual function, including import aliases. Require the matching diagnostic and show the original argument in the suggested replacement:

```text
error: `print` can block in async code; use `print_async` instead
help: import `print_async` from `standard.async` and use `propagate await print_async(value)`
```

```text
error: `println` can block in async code; use `println_async` instead
help: import `println_async` from `standard.async` and use `propagate await println_async(text)`
```

If the caller does not declare `StdoutWriteErrors` or equivalent leaves, suggest `guard await` for local handling or explain how to extend the `errors` clause. For a synchronous helper reached on the scheduler, show the call chain from the async caller to the blocking call. Suggest moving the output to the async caller or making the helper async; never suggest inserting `await` into a synchronous body.

Apply the same compiler error and fix guidance to **all blocking console output**, not just these two functions. Require these additional replacements in `standard.async`:

| Blocking call | Async replacement |
| --- | --- |
| `print_text_sync(text)` | `print_text_async(text)` |
| `flush_standard_output_sync()` | `flush_standard_output_async()` |
| `writer_write_sync(writer, text)` | `writer_write_async(writer, text)` |
| `writer_flush_sync(writer)` | `writer_flush_async(writer)` |

Preserve the original arguments, output semantics and exact error leaves (`StdoutWriteErrors` for writes, `StdoutFlushErrors` for flushes). Keep writer handles local and alive until completion. For other blocking calls, including terminal and session output, name the registered async equivalent when available. Otherwise recommend a supported nonblocking adapter or moving the call outside the scheduler. Never invent an API by changing a suffix or suggest transferring a terminal handle to a worker.

`standard.async` exports `print_async(value)` and `println_async(text)` with the same respective inputs and formatting as their synchronous counterparts. Both return cold `Promise<void errors StdoutWriteErrors>` operations. On execution, submit owned output to a bounded writer in admission order. Wait asynchronously for capacity; never drop or truncate application output on saturation. Use nonblocking I/O or a separate output service, not a scheduler worker blocked on stdout. Complete only after the full write succeeds, not merely on enqueue. Report write failure or a closed sink; this is not a flush guarantee. Cancellation removes pending writes or drains in-flight work before release; already written bytes cannot be recalled. Never replay a partial write or redirect a queued write into a new terminal session. Report a revoked output lease as `SinkClosedError`. Use transport writers for protocol replies.

For optional logging, `standard.async.diagnostic(value)` explicitly selects the [terminal coordinator diagnostic lane](../../stdlib-proposals/terminal-session-input/core-prerequisites.md). This synchronous, nonblocking, best-effort call returns `void`. In `Free`, `Active` and `Paused` escape controls and unsafe scalars, bound output and mark truncation visibly. In `Opening`, `RestorePending`, `FailedOpenRecovery` and `FailedCloseRecovery` drop immediately without writing or buffering. Count capacity drops, serialize writes with coordinator transitions and invalidate queued diagnostics on ownership or state changes. Never rely on diagnostics for application output.

## A first program

Read two files concurrently, without creating threads or abandoning the second read if the first fails:

```opal
import path_from from standard
import read_text, print_async from standard.async
import type FilesystemTextReadErrors, StdoutWriteErrors from standard.errors

##
  Description: Display both documents in a predictable order.
##
entry main = async f(args: string[]): void errors FilesystemTextReadErrors, StdoutWriteErrors =>
    let introduction = start propagate read_text(path_from('intro.md'))
    let chapter = start propagate read_text(path_from('chapter.md'))

    let first = await introduction
    let second = await chapter
    propagate await print_async(first)
    propagate await print_async(second)
    return void
```

Both reads become eligible to run before either wait. If the chapter succeeds first, its result stays owned until the second await. If either read fails first, its error propagates even while waiting for the other read. Cancel and join the other read before exiting; suppress any secondary failure. To let both reads finish and handle each failure separately, use `all_settled` below.

## Calls and types

`async f` declares the eventual success shape and the exact recoverable errors. The compiler wraps them once, at the call site. A named error set expands to the same leaves as in synchronous code. Async is part of function type identity and exported module metadata. A synchronous callback cannot silently receive an async implementation.

```opal
import string_to_int32 from standard
import read_text from standard.async
import type FilesystemTextReadErrors from standard.errors

let read_number = async f(path: FilesystemPath): int32 errors FilesystemTextReadErrors, ParseError =>
    let text = propagate await read_text(path)
    return propagate string_to_int32(text)
```

| Expression | Type or effect |
| --- | --- |
| `read_number(path)` | `Promise<int32 errors FilesystemTextReadErrors, ParseError>` |
| `start propagate read_number(path)` | `StartedPromise<int32>`; the enclosing function must cover `FilesystemTextReadErrors, ParseError` here |
| `start independent read_number(path)` | `StartedPromise<int32 errors FilesystemTextReadErrors, ParseError>`; handle the errors at await |
| `await read_number(path)` | Fallible `int32`; requires `guard` or `propagate` |
| `propagate await read_number(path)` | `int32` on success; transfer the original error otherwise |
| `yield_now()` | `Promise<void>` |
| `await yield_now()` | `void`, no domain error |

An async entry is the root scope. The runtime drives it until its children and cleanup have finished, then reports any unhandled entry error using the ordinary entry policy. There is no synchronous wait that blocks a scheduler worker. Synchronous code may construct and transfer cold promises; only async code can start or await them.

### Cold means the body has not run

```opal
# trace appends to an in-memory test log without suspending.
let announce = async f(name: string): string =>
    trace('Running {name}')
    return name

let demonstrate = async f(): void =>
    let pending: Promise<string> = announce('one')
    trace('Prepared')
    let running: StartedPromise<string> = start pending
    trace('Scheduled')
    let name = await running
    trace('Finished {name}')
    return void
```

The calls occur in order: `Prepared`, `Scheduled`, `Running one`, `Finished one`. Local `start` queues work without invoking the body inline or yielding. Test call order with a trace, not observed stdout. A worker running explicit parallel work may make progress immediately after submission.

Arguments evaluate left to right **now**, even when the body runs later. The cold promise owns the evaluated arguments, not pointers to the caller's variables:

```opal
let mutable name = 'first'
let pending = announce(name)
name = 'second'
let original = await pending
trace(original)  # first
```

In `read_number(propagate paths.at(0))`, indexing can fail before a promise exists. Reading and parsing can fail only after execution starts. Creating an async call does not move errors from argument evaluation into the promise. Infallible runtime bookkeeping follows the [existing allocation policy](../../../../language-spec/requirements/memory-model.md); exhaustion must not masquerade as a domain error. Bounded executor admission waits asynchronously for capacity, never silently drops work.

### Sequential, concurrent and parallel

```opal
# Sequential: the second read starts only after the first succeeds.
let left = propagate await read_number(left_path)
let right = propagate await read_number(right_path)
```

```opal
# Concurrent: both reads may be in flight; the await order is explicit.
let left_read = start independent read_number(left_path)
let right_read = start independent read_number(right_path)
let left = propagate await left_read
let right = propagate await right_read
```

```opal
# Parallel: two independent synchronous computations may run on different cores.
let left_job = start threaded checksum(left_bytes)
let right_job = start threaded checksum(right_bytes)
let left = await left_job
let right = await right_job
```

`threaded checksum(data)` evaluates the arguments locally and creates a cold promise. `start threaded checksum(data)` schedules the call without waiting. `await threaded checksum(data)` schedules it and waits for the result. Hardware, pool capacity and load determine whether jobs run simultaneously.

### Required keyword documentation and editor hover

Use the following summary at the top of the `threaded` keyword reference and show it directly when a developer hovers over `threaded` in the editor, without requiring a link or expansion:

> **`threaded`** prepares an isolated call on the runtime’s worker pool. `start` schedules it; `await` starts it if needed and waits for the result. The compiler rejects unsafe sharing of mutable state. No dedicated thread, fixed thread identity or separate CPU core is guaranteed. Use it on a synchronous call, not a function declaration.

Follow the summary in the reference with the checksum example above and the rejected `StringBuilder` example below. Explain that the caller chooses where to run the computation; `threaded f(...)` is not a declaration form.

### Handling errors locally

```opal
let show_number = async f(path: FilesystemPath): void errors StdoutWriteErrors =>
    guard await read_number(path) into number else err =>
        diagnostic('Could not load a number: {err}')
        return void

    propagate await print_async('Loaded {number}')
    return void
```

`await` only obtains the outcome. `guard` and `propagate` retain their normal checks, including strict guard handling. A fallible `void` operation uses no `into`:

```opal
guard await write_text(path, contents) else err =>
    diagnostic('Save failed: {err}')
    return void
```

### Labeled multiple returns

```opal
let read_pair = async f(a: FilesystemPath, b: FilesystemPath): left: string, right: string errors FilesystemTextReadErrors =>
    let first = start propagate read_text(a)
    let second = start propagate read_text(b)
    let x = await first
    let y = await second
    return left: x, right: y
```

```opal
let pending = read_pair(first_path, second_path)
let left: title, right: body = propagate await pending
propagate await print_async(title)
propagate await print_async(body)
```

The promise carries the ordered success shape plus labels in compiler metadata. Awaiting it requires ordinary destructuring or direct return forwarding. Labels cannot reorder fields and do not become ABI identity. This does not introduce a tuple type. Collection helpers initially accept only a single success value or `void`.

## One owner for every operation

Cold promises, started handles and unread settled outcomes are **consumed**, not copied. The checker tracks responsibility across branches, loop backedges, `break`, `continue`, returns and calls. A move invalidates the source. Normal paths must discharge every obligation; an unused binding or an underscore is not a discharge.

```opal
let report = async f(read: Promise<string errors FilesystemTextReadErrors>): void errors StdoutWriteErrors =>
    guard await read into text else err =>
        diagnostic('Read failed: {err}')
        return void
    propagate await print_async(text)
    return void
```

```opal
let pending = read_text(path)
propagate await report(pending)  # ownership moves to report, which handles the read
```

A cold promise may be returned by a synchronous factory when all captures can escape. A started handle belongs to its lexical scope; it cannot be returned, stored in a product, copied into a collection or captured by escaping code. No nesting a started handle inside another promise. A synchronous factory forwards the cold computation without adding an async layer:

```opal
let prepare_read = f(path: FilesystemPath): Promise<string errors FilesystemTextReadErrors> =>
    return read_text(path)
```

### Examples the checker rejects

Each fragment is a separate negative test:

```opal
read_text(path)  # discarded cold promise, even though no I/O began
```

```opal
let pending = start read_text(path)  # missing policy: use start propagate or start independent
```

```opal
let pending = start independent read_text(path)
if show_output:
    let text = propagate await pending
    propagate await print_async(text)
return void  # pending unobserved on the false path
```

```opal
let pending = read_text(path)
let running = start independent pending
let again = start independent pending  # use after move
```

```opal
let running = start independent read_text(path)
let again = start independent running  # expected a cold promise
```

```opal
let pending = start independent read_text(path)
let text = await pending  # unhandled FilesystemTextReadErrors
```

```opal
let pending = start announce('once')
let first = await pending
let second = await pending  # already consumed, even if the result was infallible
```

For a missing policy, show the operation's error set and both remedies: `start propagate` to fail the enclosing function or `start independent` to handle failure at await. Diagnostics point to creation, the first move or consumption, and the offending use or unobserved exit. A missing `await` suggestion must also mention `guard` or `propagate` when required.

### Giving up an operation explicitly

Import `discard_promise` and `cancel_operation` from `standard.async`. `discard_promise(pending)` consumes a cold promise synchronously, releases its owned arguments without running the body and does not undo argument evaluation. It cannot erase nested obligations: reject captures requiring observation or asynchronous cleanup. Neither operation accepts a settled collection.

```opal
let primary = start independent get(primary_url)
let fallback = start independent get(fallback_url)
guard await primary into response else err =>
    diagnostic('Primary failed: {err}')
    return propagate await fallback
propagate await cancel_operation(fallback)
return response
```

**Required reference and editor hover** on `cancel_operation` itself, without expanding a link:

> **`await cancel_operation(operation)`** asks this started operation and its children to stop, then waits until they have finished and released their resources. It consumes the handle. It cannot undo a write or forcibly stop a thread. A completed success is discarded. Use `guard` or `propagate` for errors remaining on the handle. Failures covered by `start propagate` already propagate through the owner.

Require direct `await` so the request cannot itself be forgotten or moved outside the scope. Cooperative stopping is success (`void`); retain the handle's remaining error set and suppression order. Cancelling a `start propagate` handle does not revoke supervision: any real declared failure still propagates through the owner, never twice through the cancellation call. A cancellation-only failure (for example, a child failed before an infallible parent reached its planned `guard`) belongs to the cancellation report, not a new checked leaf. Attach the report to an outgoing error or inherited cancellation; otherwise surface it through runtime diagnostics, never silently drop it. Drain checked results as on unwind, exposing the first unread failure and suppressing the rest; include those leaves in the inferred errors. Parent cancellation still wins and joins the subtree. In the example a genuine fallback failure can therefore prevent returning the primary response; use `guard` to implement another policy.

## Scopes, failure and cancellation

### Choose how a started operation fails

Every started child has a parent. Check the cold promise's expanded error set at each `start`, including named promises and `threaded` calls. Argument evaluation errors are handled separately before scheduling. Direct `await` of cold work is unchanged.

* **`start propagate`** checks the child's errors against the enclosing async function at the start site. On success use plain `await` to consume the result. On failure the owner records the error, stops admission, wakes any pending wait (including a channel, timer or unrelated I/O) and requests cancellation of outstanding siblings. Deliver propagation at the next compiler-verified safe point, never at an arbitrary instruction. An unrelated `guard` cannot catch it. Unwind to the function boundary using the rules below.
* **`start independent`** keeps the error on the handle. Use `guard await` or `propagate await` to observe it. A failure alone does not wake a parent waiting elsewhere, so observation can be delayed indefinitely. Independence is not detachment or immunity from cancellation: a propagating sibling can still cancel this child.
* **Plain `start`** is for an empty error set only. Reject a missing policy on fallible work. Both policies preserve the single-use obligation. Moving a handle preserves its supervision metadata; it cannot redirect propagation to another function. For fallible CPU work write `start propagate threaded compute(data)` or `start independent threaded compute(data)`.

Serialize competing decisions at the owner. The first recorded propagating failure wins (creation order for same-turn ties); suppress later failures once, not again at await. If inherited cancellation already won, retain failures in its report. Check pending propagation before resuming user code and at scope exit. Preserve committed I/O effects and drain late completions. Waking the parent is not a guarantee of bounded shutdown.

On a propagated error or inherited cancellation, unwind each exited scope in this order:

1. Stop admitting ordinary children. Drop unstarted computations without executing their bodies. Request cancellation of all outstanding started children before joining any of them.
2. Join those children, including their cleanup. Record actual failures, not synthetic errors for children that cooperatively stopped. Before dropping unused successes, drain checked outcome collections even inside completed but unawaited handles. Attach every unread failure to the outgoing error or cancellation report in input order within that child. Only ordinary values with no remaining obligations can be discarded by RC alone.
3. Run registered cleanup in reverse registration order, keeping dependencies alive. Release remaining owned slots exactly once and publish the terminal outcome.

A normal return must already have consumed the children; it still runs cleanup. An error caught by `guard` is not by itself a scope exit. The handler must still account for other live promises if it recovers or returns normally.

The propagated error is primary. Additional child failures are suppressed in child creation order, then cleanup failures in execution order. Use the runtime's owned error identity and bounded suppression metadata. On a successful body the first failing cleanup becomes primary, so declared errors must cover fallible cleanup. On inherited cancellation keep cancellation as the control outcome and carry genuine child and cleanup failures to the cancelling owner for reporting; do not turn them into a successful result. Fatal runtime defects remain fatal.

### Reporting a supervised failure

When `start propagate` interrupts an unrelated wait, preserve three distinct source locations in the failure report: the original failing operation, the supervising `start propagate` site and the owner's interrupted wait. Capture the wait before waking or unwinding the owner. Keep the original error identity and suppression order; the interrupted operation is context, not the cause. If no wait was interrupted, omit that field. Show this context when rendering the error, not as an extra unsolicited log on a handled failure.

```text
DatabaseInitializationError: Could not load snapshot
  Origin: database.op:42 — load_snapshot
  Supervised by: server.op:18 — start propagate initialize_database()
  Interrupted wait: server.op:20 — awaiting incoming connection
```

### When a later failure cannot wait

With `start independent initialize_database()`, waiting for the first client before observing initialization can hide failure forever. `start propagate initialize_database()` wakes that wait on failure. Prefer finishing initialization **before listening** when it is a prerequisite. For independent work, `standard.async` also consumes homogeneous cold batches as follows:

| Helper | Decision |
| --- | --- |
| `all` | First observed failure cancels siblings; otherwise return successes in input order. Empty succeeds. |
| `all_settled` | Wait for every outcome, even after failure. Not a prompt failure mechanism. |
| `race` | First success **or** failure wins. A fast success can cancel initialization; not a substitute for `all`. |
| `first_success` | First success wins; if all fail, report failures in input order with the first primary. |

For the last two require nonempty input (reject a known empty batch; otherwise `EmptyBatchError`). Use owner decision order, breaking same-turn ties by input position. Cancel and join losers before returning, suppress genuine secondary failures on an error and report them through runtime diagnostics on success. Preserve the union of declared errors for fallible results. Use `void` for all-void `all`. Do not use acquisitions in these batches.

### Deadlines and cooperative cancellation

Cancellation flows down the execution tree using the existing `standard.system` cancellation infrastructure. No token parameter is required on each helper. Ordinary `guard` cannot swallow parent cancellation. Check for cancellation at await boundaries, timer and I/O suspension, channel waits and explicit yields. Generated computations in cancellable contexts also check at compiler-inserted safe points. Never kill a native thread mid-operation.

```opal
import timeout, get, diagnostic, print_async from standard.async
import type StdoutWriteErrors from standard.errors

let check_site = async f(url: string): void errors StdoutWriteErrors =>
    guard await timeout(get(url), 5000) into response else err =>
        diagnostic('Request failed or exceeded its deadline: {err}')
        return void
    propagate await print_async('HTTP status: {response.status}')
    return void
```

`timeout` accepts a cold operation and a duration in milliseconds. The monotonic clock starts when the wrapper starts, not when constructed. A negative duration produces `InvalidDurationError` before starting the child; zero expires immediately. A stalled connection that has not completed by the deadline produces `TimeoutError` from the wrapper. The original operation's declared errors remain possible. A response with HTTP status 504 is a response, not local timer expiry.

At the owner’s serialized completion decision, compare the monotonic clock with the deadline. A child result wins only strictly before the deadline. At or after it, expiry wins even if the timer callback is delayed; late failure is suppressed on the timeout. Ignore stale notifications after a decision. Expiry requests cancellation and joins before delivering the error, so five seconds is not an upper bound on cleanup time. Parent cancellation is not reclassified as a timeout. Cancellation cannot undo a write already accepted by another system.

**Required reference and editor hover:** show this text directly on `timeout`, without requiring a link or expansion:

> **`timeout(operation, milliseconds)` sets a deadline, not a maximum wait.** The clock starts when the wrapper starts. If the deadline wins, the runtime requests cancellation and waits for the operation, its children and cleanup to finish before returning `TimeoutError`. A 5,000 ms timeout can therefore take longer than five seconds. Cancellation cannot undo an accepted write.

### Cancellation escalation: one deadline API, three mechanisms

`timeout(operation, milliseconds)` is the only deadline wrapper. The caller specifies a deadline, not a cancellation mode. Use cooperative cancellation for runtime operations and compiler checkpoints for generated code automatically. Only a **process boundary** permits escalation to forced termination, and creating that boundary is explicit. Never silently spawn a process, weaken a requested guarantee, detach live work or forcibly stop an in-process thread.

| Work reachable from a cancellable call | Required behavior | Cost or limitation |
| --- | --- | --- |
| Runtime I/O, timers, channel and admission waits | Wake the waiter, cancel or disarm the registration and drain racing completions before release | Efficient; needs a cancellation-aware backend |
| Generated Opalescent computation | Check inherited cancellation at safe points and enter generated cleanup | Adds checks and cleanup edges; not native preemption |
| Native operation with a trusted cancellation adapter | Invoke its cancellation protocol and await acknowledgement of quiescence | Requires operation-specific integration and review |
| Native operation without such a contract | Assume uninterruptible. Require explicit process isolation for a deadline, or explicitly accept potentially unbounded waiting off the scheduler without a deadline | A running native call may never return |

#### What the compiler must know

Infer cancellation capabilities transitively, alongside but distinct from blocking and transfer safety. A function may be safe to run on another thread yet impossible to stop there. Follow calls, captures, callbacks, generic instantiations, cleanup and native imports through dependencies. Compute a conservative summary across recursive calls and all possible callback targets. Preserve it in exported module metadata, function values and cold promises, including across factories and aliases. Check compatibility on linking and hot reload. Missing, stale or unverifiable summaries cannot establish cancellability. Do not let type erasure, a wrapper marked `async`, `threaded` or a package author's annotation upgrade a capability.

Treat foreign code as uninterruptible by default. Only a trusted runtime binding with a reviewed contract for cancellation, completion races, storage lifetime and cleanup can establish native cancellation support. For a short nonblocking native primitive, the binding may instead establish bounded return and a check at the next safe point after ownership and cleanup registration are complete. An arbitrary declaration is not proof. Unknown memory or thread effects still fail the separate in-process safety checks.

Enforce this at the point where work is scheduled or constrained. Never run blocking calls on scheduler workers. `run_blocking` explicitly accepts waiting for a running call to return **only** when its other isolation requirements hold. Queued work can be removed. Reject `timeout` when any reachable in-process native operation lacks a trusted stop or bounded-return contract, even through a dependency. Waiting indefinitely **for input** is fine if the wait can be cancelled. Check every helper on the path, not just the outer promise. Directly awaiting that path without a deadline still joins on parent cancellation and can delay shutdown. This is a static admission check, not a second timeout API. It does not promise a wall-clock bound for cleanup.

For example, an imported `resize_image` may use `run_blocking` internally. The application author should not have to inspect the package source:

```opal
let image = propagate await timeout(resize_image(data), 5000)
```

```text
error: deadline reaches uninterruptible native work
  resize_image -> decode_image -> native_png_decode
  No trusted cancellation adapter is registered for native_png_decode.
  Use isolated resize_image(data) if its inputs and result can cross a process boundary.
```

Report the call site, dependency chain, first unsupported boundary and applicable remedies. If transfer is impossible, explain which value prevents it; suggest a supported adapter or restructuring the call instead. Changing a dependency from pure Opalescent to uninterruptible native code must cause rechecking, not silent fallback.

#### Automatic lowering and safe points

Ordinary Opalescent library authors need no tokens, hand-written polling loops or per-function lowering. The compiler generates cancellable paths through synchronous helpers called from async and threaded work. Insert checks at loop backedges, recursive cycles and bounded chunks of long-running standard-library computations. Allow batching or vectorization only if no unbounded path can skip checks. Keep ordinary synchronous-only code free of cancellation polling. Measure throughput, code size and delay between checks before choosing a polling interval.

A check observes an inherited stop request or expired monotonic deadline, even when the owner cannot yet run its timer callback. Publish a stop request through synchronized runtime state for other workers; only the owner decides the final outcome. A check is **not** a scheduler yield or permission to interrupt arbitrary code. Other local work still needs scheduler turns. Preserve `yield_now()` and the fairness diagnostics below.

Extend Perceus analysis through the new unwind edges. Check only where ownership, borrows and partially initialized slots have known cleanup states, never halfway through a transfer or runtime mutation. Unwind synchronous frames through generated cleanup to the async owner; release initialized values once, join children before releasing their dependencies and respect cancellation shields. Do not turn cancellation into an error caught by ordinary `guard`. Native adapters, not generated polls, handle time spent inside foreign code.

#### Explicit supervised processes

```opal
let image = propagate await timeout(isolated resize_image(data), 5000)
```

`isolated` prepares a cold process operation, not a dedicated thread or a second deadline. Evaluate arguments locally as usual; execute the named call in the child, driving an async callee to completion there. Do not run the native body while constructing the promise. Normal `await` and fallible `start` policies apply. Unlike `threaded`, the child has its own address space and runtime. Require a child-loadable entry and checked, owned, serializable arguments, results and error packets. Reject borrowed pointers, live resources, local endpoints and dependencies on parent mutable state. At this boundary, the parent checks the supervisor and transfer code, not the child's ability to stop cooperatively. The child still enforces its own scheduler, ABI and memory rules. Isolation contains unknown cancellation behavior; it does not validate an unsafe ABI or provide a security sandbox.

Reject nested isolation in the first version. Track process creation transitively through helpers, callbacks and native dependencies. Reject child entry points that could launch descendants or whose process-creation effects are unknown. A native binding may be trusted not to spawn processes without being trusted to stop cooperatively. Reaping only the immediate child is insufficient if descendants can outlive it.

Use an explicit OS handle allowlist at launch: only dedicated supervisor IPC endpoints may cross. Do not inherit listeners, client sockets, files, terminal handles or unrelated pipe ends. Connect standard input to EOF and raw stdout/stderr to null sinks. Route language diagnostics through bounded, nonblocking IPC to the parent coordinator, respecting its drop and transition rules; do not grant a child terminal ownership. Fail launch if handle restrictions cannot be enforced.

Bound process admission and message bytes. Use a dedicated supervised child per independently terminable operation; never terminate unrelated requests. Charge launch and transfer time to the deadline. Cancellation before launch removes queued work. After launch, request cooperative stop first. After a finite runtime-configured grace period, request OS termination if necessary, drain or close IPC and reap the child before reporting it gone. No escalation can move a stuck thread into a process after the fact. Startup, serialization and IPC overhead, plus different process-local state, are why isolation is explicit.

Preserve declared application errors and add typed launch, transfer, communication and unexpected-exit failures to the cold promise. Keep timeout or inherited cancellation primary when it won; record genuine late failures without inventing an application failure for requested termination. Forced exit can skip child `defer` and `using` cleanup. Parent cleanup still runs. External writes may survive: report an unknown outcome where appropriate and never assume rollback or replay the operation automatically.

### Graceful shutdown and its limits

`standard.async` supplies a shutdown signal (`wait_for_shutdown`), `stop_accepting` on listeners, and `shutdown_gracefully` on service scopes. Before iteration, obtain a scoped `shutdown_control()` capability that can signal the service without borrowing the exclusive stream. `stop_accepting` is idempotent: atomically seal connection admission and stop request admission on existing sessions, including HTTP keep-alive. Intentional stop wakes pending accepts and idle request reads as normal end-of-stream, not failure. Serialize admission against stop at the request queue: drain already admitted requests and replies, reject later submissions without execution and close idle peers. Keep genuine transport errors distinct. Let accepted requests drain until a monotonic grace deadline, then request cancellation of **all** remaining children before joining any. Keep dependencies such as the database owner alive until their users drain. Give cleanup its own budget and report pending task IDs, resources and last progress on expiry. An expired budget is a diagnostic, not permission to release live storage or claim that shutdown finished.

Keep waiting and reporting progress for in-process work. Escalate only for explicitly isolated children as above. Neither a shutdown budget nor `timeout` guarantees reclamation by a fixed wall-clock instant: even process exit can be delayed in kernel I/O.

## Resource lifetimes

`using` binds a resource with a known close operation. An async acquisition returning such a resource is legal only directly in `using … = propagate await …` (the scoped listener stream below owns its accepted resources internally); reject every form of `start`, storage, batching and ordinary awaits of acquisitions. A native acquisition adapter must close any resource produced after cancellation and join that close before reporting cancellation. Successful acquisition registers the close before the next cancellation point. Failed acquisition registers nothing. Scope exit joins users before closing the resource. A resource, or cold promise borrowing its capability, cannot escape the owning scope. An exclusive resource cannot be lent to overlapping operations.

```opal
let copy_report = async f(source: FilesystemPath, output: FilesystemPath): void errors ReportErrors =>
    using reader = propagate await open_reader(source)
    using writer = propagate await open_writer(output)
    let text = propagate await reader.read_text()
    propagate await writer.write_text(text)
    return void
```

If the writer fails to open, the reader closes. If writing fails, the writer closes before the reader. `ReportErrors` must cover both open operations, reading, writing and both closes. A failed write remains primary even if both closes fail.

For both synchronous and asynchronous acquisitions, successful acquisition and cleanup registration form an indivisible cancellation-safe transition. A pending stop is delivered only after the owner has installed cleanup or the adapter has released the resource. This applies inside generated helpers and across their returns. For manual `defer` pairs like the lease below, require immediate registration with already available arguments and no intervening fallible work or suspension. Reject an unprotected acquisition if the compiler cannot establish the pairing; prefer `using`. Never insert a checkpoint in the gap. If registration itself fails, release the acquired resource before unwinding.

`defer` registers **one call**. It evaluates and owns its arguments now and invokes the callee on exit. Use a named helper for multi-step cleanup. Registering a fallible call requires explicit handling; `propagate` below applies when cleanup runs.

```opal
let generate_preview = async f(path: FilesystemPath): string errors PreviewErrors =>
    let scratch = propagate await create_scratch_directory()
    defer propagate await remove_scratch_directory(scratch)
    let lease = propagate acquire_preview_lease(path)
    defer release_preview_lease(lease)
    return propagate await render_preview(path, scratch)
```

Release the lease first, then remove the directory. Cleanup runs under a cancellation shield: inherited cancellation cannot skip later actions. It may await its own scoped cleanup operations, not launch unowned work. A shield does not guarantee an external service will respond; cleanup APIs need bounded shutdown contracts. RC destruction itself remains synchronous and never starts hidden asynchronous work.

## Batches in `standard.async`

`all_settled` consumes a homogeneous group of cold promises. Starting the batch schedules every member and waits for **all** outcomes in input order. A member failure does not cancel siblings. Empty input completes with zero outcomes. Parent cancellation still cancels and joins the group.

```opal
import path_from from standard
import all_settled, read_text, print_async from standard.async
import type StdoutWriteErrors from standard.errors

##
  Description: Report each document independently, including missing files.
##
entry main = async f(args: string[]): void errors StdoutWriteErrors =>
    let documents = await all_settled([
        read_text(path_from('intro.md')),
        read_text(path_from('missing.md')),
        read_text(path_from('end.md'))
    ])

    for document in documents:
        guard document into text else err =>
            propagate await print_async('Document unavailable: {err}')
            continue
        propagate await print_async(text)
    return void
```

For completion times 100 ms (success), 200 ms (failure), 500 ms (success), the loop begins after 500 ms and sees success, failure, success. The failure is not thrown by the outer await. `guard document` extracts a completed outcome synchronously, following the existing guard idiom for weak handles. A settled `void` outcome uses `guard document else err =>`. No user-written variant dispatch is required.

The bracketed input above is a consuming batch literal in this context, not a copyable array of promises. Reject duplicate moves, mixed success types and aliases. The result is a single-pass checked collection of `SettledPromise<T errors E>` with the union of member errors. Iteration transfers one obligation per element. `continue` requires handling that element; `break` or normal return with unread elements is rejected. During exceptional unwind, attach unread failures to the outgoing failure or cancellation report. Do not silently discard them. A child stopped by group cancellation does not appear as a domain failure in a normally returned batch.

### Bounded work

```opal
import map_concurrent, get, diagnostic, print_async from standard.async
import type StdoutWriteErrors from standard.errors

let check_sites = async f(urls: string[]): void errors StdoutWriteErrors =>
    let responses = await map_concurrent(urls, 8, get)
    for response in responses:
        guard response into page else err =>
            diagnostic('Unable to reach site: {err}')
            continue
        propagate await print_async('Status: {page.status}')
    return void
```

`map_concurrent` takes inputs and an async function, not started handles. Construct the next operation only when a slot opens. At most eight calls are active here. For all bounded helpers accept a positive `int32` from configuration. Reject nonpositive constants; dynamic limits add `InvalidConcurrencyLimitError` to the helper's cold promise. Validate when execution starts, before consuming any source item or invoking any callback. Handle the error according to the start policy or at direct await. Proven positive limits add no error. Results follow the same checked settlement rules as `all_settled`. Limiting active calls does not bound the memory needed to retain every result; use streams for large or unbounded sources.

## HTTP requests

`standard.async` exports `get`, `head`, `options`, `delete`, `post`, `put` and `patch`. The first four take a URI string. The last three also require an `HttpBodyRequest` with a `body` field. The required field is `body: HttpBody`. `text_body(value: string): HttpBody` and `bytes_body(value: Bytes): HttpBody` produce owned payloads with media types. The request type is nominal: an unrelated record with a similarly named field does not qualify. `standard.async.http` supplies HTTP-specific constructors and types. URI validation and transport run when the promise starts.

```opal
import get, print_async from standard.async
import type StdoutWriteErrors from standard.errors
import type HttpRequestErrors from standard.async.http

##
  Description: Print the status and size of the returned resource.
##
entry main = async f(args: string[]): void errors HttpRequestErrors, StdoutWriteErrors =>
    let response = propagate await get('https://www.example.com')
    propagate await print_async('Status: {response.status}')
    propagate await print_async('Bytes: {response.body.length}')
    return void
```

A buffered `HttpResponse` has `status: int32`, `headers: HttpHeaders` and `body: Bytes`. Receiving a valid 404 or 503 is a completed exchange. `ensure_success()` explicitly checks for 2xx and may produce `HttpStatusError`. `text(): string errors InvalidUtf8Error, EmbeddedNulError, AllocationFailureError` validates the full byte sequence first, rejects even valid UTF-8 containing a zero byte rather than truncating it, then allocates the string. Use `body` for arbitrary bytes. Neither operation repeats the request.

```opal
let response = propagate await get(url)
if response.status is 404:
    propagate await print_async('No document at this address')
    return void
propagate response.ensure_success()
let text = propagate response.text()
propagate await print_async(text)
```

### Sending typed bodies

```opal
import post, put, patch from standard.async
import text_body, bytes_body from standard.async.http
import type HttpBodyRequest from standard.async.http

let publish = async f(url: string, content: string, replacement: Bytes): void errors PublishErrors =>
    let creation = new HttpBodyRequest:
        body: text_body(content)
    let created = propagate await post(url, creation)
    propagate created.ensure_success()

    let update = new HttpBodyRequest:
        body: bytes_body(replacement)
    let replaced = propagate await put(url, update)
    propagate replaced.ensure_success()

    let correction = new HttpBodyRequest:
        body: text_body('corrected title')
    let corrected = propagate await patch(url, correction)
    propagate corrected.ensure_success()
    return void
```

`text_body` denotes UTF-8 text; `bytes_body` denotes binary content. The endpoint must accept the chosen media type. A typed JSON codec, when available, must expose serialization errors before constructing a request:

```opal
let body = propagate json_body(profile)
let request = new HttpBodyRequest:
    body: body
let saved = propagate await post(url, request)
propagate saved.ensure_success()
```

```opal
# Rejected independently: missing request, then wrong body representation.
let missing = post(url)
let wrong = patch(url, 'raw text')
```

`HttpRequestErrors` must enumerate the backend's actual recoverable URI, resolution, connection, TLS, deadline, protocol, redirect and response-size failures. Keep status checks, decoding and serialization out of that set. Put finite limits on pool queues, redirects, buffered bytes and decompression. Verify certificates and only follow GET and HEAD redirects on the same origin (scheme, host and effective port); report `HttpRedirectError` before contacting another origin. Never automatically replay a non-idempotent write. Convenience calls reuse a runtime-managed connection pool. A cancelled exchange may return a connection to the pool only once the protocol state is safe for reuse.

## Streams, channels and blocking code

`for await` suspends for each item. `propagate` next to the source handles iteration errors, not errors in the loop body. Acquisition errors are separate. End-of-stream is normal completion, not a fabricated error or a sentinel item.

```opal
let download = async f(url: string, destination: FilesystemPath): void errors DownloadErrors =>
    using response = propagate await get_stream(url)
    propagate response.ensure_success()
    using output = propagate await open_writer(destination)
    for await chunk in propagate response.body:
        propagate await output.write_bytes(chunk)
    return void
```

Do not request another chunk before the write completes. Bound any internal prefetch. Early exit finalizes the iterator and cancels and joins its producer before releasing its source. An iterator must not close the same underlying resource twice when combined with `using`.

```opal
let consume = async f(messages: AsyncStream<string errors MessageErrors>): void errors MessageErrors, StdoutWriteErrors =>
    for await message in propagate messages:
        propagate await print_async(message)
    return void
```

For an infallible stream write `for await message in messages:`. For a bounded local channel, sending waits for room; closing the sender ends iteration after queued items drain. Closing the receiver wakes blocked sends with a typed error. A cancelled send must either commit once or return ownership to cleanup, never enqueue twice.

```opal
let publish_names = async f(sender: Sender<string>): void errors SendErrors =>
    defer sender.close()
    propagate await sender.send('Ada')
    propagate await sender.send('Grace')
    return void

let show_names = async f(): void errors ChannelErrors, SendErrors, StdoutWriteErrors =>
    let sender, receiver = propagate channel<string>(1)
    let producer = start propagate publish_names(sender)
    for await name in receiver:
        propagate await print_async(name)
    await producer
    return void
```

Joining the producer **before** draining a capacity-one channel could deadlock. The sender is moved into the producer; the close registration retains the endpoint for cleanup without creating another open sender. The receiver is consumed by iteration. Scope cancellation wakes channel waits before joins. Structured ownership cannot prevent arbitrary protocol deadlocks.

Known blocking calls, including transitive calls through synchronous helpers, are forbidden on async workers. Use the async API when available. Otherwise submit a checked synchronous function and owned inputs to a separate bounded blocking pool:

```opal
import run_blocking from standard.async

let data = propagate await run_blocking(legacy_read_sync, path)
```

The call itself happens in the pool, not during argument evaluation. Isolation and transitive cancellation checks apply to the function, arguments, result and errors. The example assumes an isolated-worker-safe binding; if its native call is uninterruptible, this path cannot be wrapped in `timeout` in-process. Cancellation can remove queued work; an uninterruptible native call must finish before its storage is reclaimed. Never return a pointer into the caller's suspended frame to a blocking thread.

### Concurrent streams and scoped task groups

Prefer `for_each_concurrent(source, limit, handler)` from `standard.async` for a live stream. The callback is an async function returning `void`; the cold promise declares source and callback errors plus any limit error, handled according to the start policy or at direct await. Unlike `map_concurrent`, it retains no result history.

```opal
let serve_queries = async f(address: string, limit: int32): void errors ServerErrors =>
    using listener = propagate await listen_tcp(address)
    propagate await for_each_concurrent(listener.connections, limit, handle_client)
    return void
```

Reserve capacity **before** requesting the next item. Reclaim a slot only after callback cleanup. Observe completions even while waiting for the next item, including when no more connections arrive. On normal end drain active children; on first unhandled callback or stream failure stop pulling, wake pending reads, cancel and join peers and finalize the iterator. Preserve failure and suppression rules. Catch expected disconnects and malformed requests inside `handle_client` so one peer cannot stop the service. Stop accepting before draining; bound buffered bytes independently of handler count. No detached work.

The listener stream accepts into a runtime-owned per-item scope. Lend the exclusive connection capability to one callback until its children finish, then close exactly once, including cancellation between acceptance and dispatch. This is not a raw `ref`, a copyable socket or permission to return the connection. No overlapping exclusive uses. Closing the stream stops accepts, not sockets already lent. Ordinary acquisitions still require `using`.

For heterogeneous work `using group = propagate await task_group(limit)` creates a bounded group. `propagate await group.submit(work())` consumes a cold `void` operation, waiting for capacity without blocking a worker. `propagate await group.finish()` seals admission and drains. Normal close implies finish; exceptional close cancels and joins. A completed child failure seals the group, wakes pending submitters and cancels siblings immediately. Surface the primary once at the next submit, finish or close, with secondary failures suppressed. Infer the union of submitted errors at all observation sites. Reject captures that cannot live until group cleanup; a per-item socket cannot be moved to an outer group. Cancelled or rejected submissions release unstarted inputs exactly once. Do not wait for a slot in the same saturated group from one of its children.

### Request and reply channels

* Require recursively safe-to-drop payloads for both channel kinds. Reject cold or started work, unchecked outcomes and scoped resource capabilities even inside containers. A moved reply sender is allowed because disposal explicitly signals `ReplyMissingError`.
* `channel<T>(capacity)` has one receiver. `sender.clone_sender()` creates another independently closable local producer. Close or drop each endpoint exactly once. Only the last sender ends input, after queued messages drain. Serve blocked senders in arrival order, skipping cancelled waiters. Receiver close releases queued items and wakes all senders with `ReceiverClosedError`. Do not transfer endpoints across worker domains.
* `reply_channel<T>()` returns labeled `sender, receiver` for one response. A request may **move** the sender into a message; the message is not copyable. `send_reply(sender, response)` consumes the sender and deposits one owned result without waiting for a socket or queue slot. A vanished receiver produces `ReceiverClosedError`. `await receive_reply(receiver)` consumes the receiver; losing the sender without a reply yields `ReplyMissingError`. Cancellation closes the waiting endpoint. Serialize delivery against close and release undelivered payloads once.
* A database owner receives requests from a bounded queue, applies one state transition at a time and hands the outcome to the reply endpoint. Only the network handler awaits socket output. Limit outstanding response bytes as well as request count; reject overload before execution or reserve response capacity. A slow reader must not hold the database owner hostage.

### Transport surface

`standard.async.tcp` provides `listen_tcp`, `connect_tcp`, `listener.connections`, `listener.stop_accepting()`, `connection.read_bytes(maximum)`, `connection.write_all(bytes)` and bounded framed readers/writers. Direct `connect_tcp` acquisition uses `using`. Reads can be short; distinguish clean EOF from a truncated frame. A write completes only after all bytes are accepted locally, not after peer processing. Report partial progress or retire a connection after interrupted writes; never silently replay. Use nonblocking readiness or completion notifications, not one blocking worker per socket. Specify typed bind, accept, connect, read, write, framing, size, timeout and close errors. Bound backlog, active clients, idle time and per-peer buffers.

`standard.async.http` adds `HttpServer`, `listen_http`, `server.requests` and `server.stop_accepting()` with the same scoped dispatch rules. Each exchange exposes method, URI, headers and a bounded request body stream. Send one buffered response with `respond` or acquire a scoped response writer with `begin_response`, await each `write_bytes` and finish or abort it on close. After headers commit, abort incomplete output rather than sending a second status. Limit headers, body, in-flight exchanges and response bytes; enforce protocol ordering and drain or retire incomplete exchanges before reuse. Backpressure must reach the producer. Keep a streaming client (`get_stream`) alongside pooled buffered clients.

## Three runnable projects built alongside async

Build these under `test-projects/` during implementation, not as demonstrations written after the runtime is finished. Start them in the order below; finish each live integration when its transport exists. Keep the small, single-feature compiler fixtures as well. Each project ships its own `opal.toml`, `src/main.op`, tests and README with `opal run`, `opal test`, expected behavior and any live prerequisites. Keep `test-projects/small-database` unchanged.

### Required Opalescent red-green-refactor cycle

For **each behavior in each project**, including test-double support, follow the [native testing guide](../../../native-testing.md):

1. **Red:** write the next `scenario` / `it should` in `tests/**/*.test.op` first. Run `opal test --root test-projects/<project>` and record the expected failure. A missing language feature may initially block compilation; once it compiles, demonstrate the behavioral assertion fails before implementing the behavior.
2. **Green:** implement the smallest working slice and rerun the Opalescent scenario. If the slice needs a compiler, runtime or testing feature, drive that feature from the failing Opalescent case. Rust tests supplement this evidence; they do not replace it.
3. **Refactor:** separate effects from application logic, simplify the Opalescent code and rerun the project suite and relevant regression fixtures. Record the red case, green result and refactor check in the implementation checklist before proceeding.

For example, start the first project's clock rules with a real assertion, not a screenshot:

```opal
import greeting_for_hour from ../src/greeting

scenario local greetings:
    it should switch to afternoon at noon:
        f(): void =>
            expect greeting_for_hour(12) to be 'Good afternoon'
            return void
```

**Test harness prerequisite:** extend `opal test` to drive async scenario bodies to completion, including cancellation and cleanup. Keep World setup and teardown scoped to each attempt. Configure doubles synchronously and pass owned, test-scoped capabilities into async code, never a borrowed World across suspension. Use production-facing interfaces; no test-only branches in application code or `standard.testing` imports in production modules.

Inject a scripted transport at the same request boundary used by the live client. Select the transport per attempt before creating cold work; carry it through child tasks. Do not rely on a single mocked import edge. Deny external network access in offline test workers even on an unmocked path; test that bypass explicitly. Verify expectations after all children and cleanup finish, before disposing of the test fixture. For loopback tests, both TCP and HTTP listeners must support binding port zero and exposing the actual endpoint through `bound_address()`; keep the listener open rather than probing and rebinding a free port.

Provide Opalescent-authored request stubs and mocks: script method, URI, body, status, headers, response bytes, delay, error, disconnect and cancellation; record requests and verify count, order where required, payload and outstanding expectations. Unexpected traffic fails the test, never falls through to the internet. Prove the harness catches a wrong URI, an extra call and an unmet expectation with negative fixtures. Test cancellation before and after dispatch with a virtual clock. Also inject local time, location, terminal size and a frame sink. Reset everything per attempt. Script incoming frames and capture replies for server tests; add real ephemeral loopback tests separately. Default tests require no public network, device location, real terminal or wall-clock sleeps. Live weather checks are opt-in only.

### 1. `weather-greeting` — animated terminal startup

Run a short, original hand-drawn terminal animation. The first frame is a tiny cloud in the center of the current terminal. Give it a gentle bob and a few changing contours while location and weather resolve. Start rendering **before** either lookup completes. Keep a brief visible loading beat even for an immediate response. Once the condition is known, grow the same cloud outward over successive frames: reveal sky around its edges, part it for sunlight, or gather droplets underneath it for rain. Expand the scene to the whole viewport without a blank frame, hard cut, restart of the cloud motion or a pasted weather report. Animate the resulting weather briefly, then restore the terminal and exit.

* **Location and time prerequisites:** add an Opalescent standard-library facility for the PC's approximate current locality, with a permission-aware host provider, city, optional region and typed denied, unavailable and unsupported outcomes. Prefer an explicit user override; otherwise ask permission before using and disclosing a locality to the weather service. Use only a coarse city/region query, never silently transmit precise coordinates or substitute IP-based guesses. Give the permission prompt and locality lookup a shared finite deadline. Require a cancellable or bounded-return provider; otherwise report unsupported without invoking it. On expiry, denial or unavailability, skip the GET, keep the greeting and show a neutral scene. Advance virtual time against a stalled prompt and a stalled provider separately; assert cancellation, cleanup and zero requests. Provide local civil time with the system time zone and daylight-saving rules; frame timing uses a separate monotonic clock.
* **Live request:** use `standard.async.get` over HTTPS to `wttr.in` with a percent-encoded locality path and [custom text format](https://github.com/chubin/wttr.in#one-line-output), e.g. `https://wttr.in/Orlando%2CFL?format=%25C&lang=en` (`%C` denotes condition text). Bound response bytes and waiting time, check status, decode and normalize text. Map clear, partly cloudy, overcast, rain, thunder, snow and fog to distinct original scenes. Unknown or malformed text, non-success status, transport failure and timeout produce a friendly fallback, not a hung loading screen. Never render untrusted response bytes or terminal controls.
* **Minimal rendering:** follow the [Game of Life frame loop](../../../../test-projects/game-of-life-full/src/main.op). Compose complete rows synchronously in memory. Pace frames with the existing async timer instead of `frame_clock_wait_next_sync` so the weather lookup can progress. Await one small output adapter that reuses the existing terminal row-drawing backend. Use nonblocking output or hand owned frame data to the runtime output service, never blocking the scheduler or transferring terminal handles. Finish or cancel the current write before submitting another. No new async terminal session or input API is required.
* **Presentation:** overlay `Good morning` from 05:00, `Good afternoon` from 12:00, `Good evening` from 17:00 and `Good night` from 21:00 until 05:00. Right-align the locality (e.g. `Orlando FL`) in the upper right when available. Clip by display cells; on small terminals prioritize the greeting. When the output adapter reports a size change, redraw at the same animation progress. Support reduced motion and a plain non-interactive summary. Leave terminal modes unchanged and restore any cursor or styling changes on success, error or cancellation.
* **Code and tests:** keep the location and HTTP adapters, condition parser, greeting rules, hand-authored sprite data, frame composition and output adapter separate. A single renderer owns output; feed it timer ticks and one weather outcome through a bounded local channel. Stop and join producers on exit. Test each hour boundary, permission denial with zero requests, the exact outgoing GET, every condition and fallback, delayed and instant responses, resize, reduced motion and cancellation. Compare deterministic cell grids at loading, intermediate expansion and full reveal; assert the cloud stays anchored during the transition, the revealed region grows and no intervening frame is blank. Include a human visual check for smoothness and charm.

### 2. `small-database-mutations` — minimal state-changing requests

Start from a separate copy of `test-projects/small-database`. Reuse its parser and mutation functions. Add only a small loopback TCP endpoint that accepts one bounded framed statement per request, applies `CREATE TABLE`, `INSERT`, `UPDATE` or `DELETE` to one in-memory owner and returns a success acknowledgement or error. No row queries, persistence commands, HTTP, client application or concurrent execution required. Reject unsupported and malformed requests without changing state. Keep the state across connections for the server lifetime.

Both database projects require checked UTF-8 frame decoding. Bound the declared byte length before allocation, assemble the complete frame, reject invalid UTF-8 and embedded NUL before parsing, and never execute a partial statement on EOF. Test each rejection against unchanged state, plus a valid multibyte character split across reads.

Drive the handler with Opalescent tests that inspect resulting state directly, including invalid mutations and duplicate creates. Then prove on loopback that one connection can create a table and a later one can insert into it. Verify acknowledgements and failure replies without adding a network read API. Stop here; reserve the richer protocol for project three.

### 3. `small-database-extended` — full database implementation

Start a fresh project from `test-projects/small-database` rather than expanding the minimal server in place. Preserve the REPL and extract query execution from terminal input and printing. **The server must accept requests from multiple clients and send the corresponding responses back to each requesting client.** Include a client that sends requests and reads replies over real loopback TCP, then test the same engine through HTTP. Use bounded length-prefixed UTF-8 frames with request IDs for TCP, including multiline results. `QUIT` ends one session, not the server.

Run the existing synchronous parser and short database operations inside a single state owner. Replace blocking snapshot I/O with async reads and atomic replacement. Serialize saves with mutations initially; if allowing concurrent snapshots, never install an old saved state over newer writes or mark a newer revision clean. Return rows, mutation counts or typed query errors, not captured stdout. Distinguish in-memory acceptance from snapshot persistence across an ordinary restart after `SAVE`. Atomic replacement alone does not guarantee stable storage after power loss.

**Lost acknowledgement:** a client sends `INSERT INTO users VALUES (42, 'Justin');`. The owner publishes the new state, then the socket disconnects before the reply arrives. The row exists; the client cannot infer failure from EOF or timeout. Repeating the insert could create a second row. Cancellation before the commit decision may withdraw the request; after commit it cannot roll back publication. Report an unknown outcome to the client and never automatically retry. A correlation ID alone does not deduplicate: safe retries require recording the request identity and outcome with the mutation for a defined retention and recovery window.

Test two simultaneous inserts without lost updates, a stalled client beside a healthy one, a bad query followed by a good one, fragmented frames, disconnects on both sides of commit, explicit save/restart, overload and graceful shutdown with no leaked connections. Use deterministic barriers for commit races, not sleeps.

## Execution domains and Perceus

The [current memory contract](../../../../language-spec/requirements/memory-model.md) requires serialized access to counts **and registries**. Merely putting a queue on each thread would violate it. Keep local async usable on one worker before enabling parallel domains. Do not enable arbitrary generated code on multiple workers until the following boundaries hold.

### Local suspension

A worker runs many lightweight executions on one local queue. A suspended execution occupies a compiler-generated state frame, not a native stack, OS thread or private heap. The frame owns live values, outstanding child records, cleanup registrations, resume state and result storage. The worker may run another execution while a timer or I/O operation is pending.

* Extend RC analysis over suspension, resumption, propagation and cancellation edges. Preserve earlier operands while later ones suspend. Transfer initialized slots once and clear them. Preserve weak observation and reuse rules; a suspend point alone is not proof of last use.
* Reject `ref` and `mutable ref` parameters on async functions. Neither raw borrows nor mutable captures may escape into a promise. Synchronous helpers may borrow a local if the borrow ends before suspension.
* Use an owner-side completion record with a generation identifier. Native callbacks publish data or wakeups, never touch local managed pointers. Disarm or drain registrations before freeing records. A stale completion cannot resume a recycled frame. Cancellation and completion cannot both publish results.
* Pin the originating module version through the last resume, cleanup and drop callback. Preserve the stable 24-byte RC header. Scheduler links must not form strong cycles with the children they own.

```opal
# Rejected: storing this parameter in a cold computation already escapes it.
let increment_later = async f(mutable ref count: int32): void =>
    await yield_now()
    count = count + 1
    return void
```

```opal
# Allowed: each synchronous borrow ends before returning from increment.
let increment_twice = async f(initial: int32): int32 =>
    let mutable count = initial
    increment(mutable ref count)
    await yield_now()
    increment(mutable ref count)
    return count
```

### Scheduler fairness and diagnosing stalls

Use a finite per-worker budget of ready continuations **and** immediately ready awaits, including fast paths of all suspendable built-ins. Non-suspending `diagnostic` is not a checkpoint; a diagnostic-only loop merits the same warning as a compute loop. At exhaustion poll both I/O and monotonic timers without blocking, service cancellation, enqueue the current continuation at the tail and give older runnable work a turn. Also poll when idle, blocking only until the next event or timer. Bound each source's dispatch batch so a flood of completions cannot starve runnable work or another event source. Publish the budgets and make them configurable in deterministic tests. No extra yield inside `start` or ordinary synchronous code.

A loop with no suspension point can still monopolize its worker. Warn on obvious unbounded async loops without a possible suspension and on measured long turns in debug runs, including time inside synchronous helpers. Split scans into bounded chunks and `await yield_now()` between them, ending borrows first, or move independent CPU work to `threaded`. This is cooperative fairness, not a wall-clock latency guarantee.

`standard.async.debug` supplies `async_snapshot()` and `format_async_snapshot(snapshot)` for bounded, read-only task inspection. Return stable task and parent IDs, creation and current wait sites, last progress, pending timers, channel occupancy/capacity and waiter IDs, resource owners, queue depths and worker busy time. Mark truncated or stale observations. Never capture payloads, query text or managed pointers. A watchdog outside a stalled worker must be able to read published progress without acquiring that worker's locks. Enable detailed sites in debug/test builds; bound overhead and data retention.

```text
Possible async stall (no progress during observation window)
Task 14 database_worker at database.op:42: waiting to send on channel 7 (1/1)
Task 18 handle_client at server.op:61: waiting for task 14 before draining channel 7
```

Report known wait cycles with their source locations and suggest draining before awaiting the producer. Distinguish external waits and pending timers from a closed cycle. A quiet listener is not a deadlock. Expose diagnostics on demand or after a configurable no-progress interval; never cancel work solely on this heuristic.

### Parallel submission and return

A bounded CPU pool owns independent execution domains. Local continuations stay with their owner. Idle workers can steal **not-yet-started transferable jobs**, not suspended frames. No worker blocks waiting for a free worker to run its child. Yield on queue pressure and keep servicing completions. Distribute independent work before building large local graphs.

```opal
import bytes_count from standard
import map_threaded, print_async from standard.async
import type StdoutWriteErrors from standard.errors

let count_lines = f(data: Bytes): int64 =>
    let lf: uint8 = 10
    return bytes_count(data, lf)

let show_counts = async f(files: Bytes[]): void errors StdoutWriteErrors =>
    let counts = await map_threaded(files, count_lines)
    for count in counts:
        propagate await print_async(count)
    return void
```

Here the callback is infallible, so `map_threaded` can return ordinary ordered values. Fallible callbacks produce the same checked settled collection as the concurrent map. Parallel helpers must preserve the input order regardless of scheduling.

1. Check the callee and its transitive effects, captures, module globals, arguments, return values and error payloads. Reject unknown native effects, worker-local handles, `Weak<T>`, builders and references. Reject aliases to mutable local state even through an apparently immutable record. A copied primitive or immutable byte sequence is admissible.
2. Export an owned transfer packet on the originating worker. Initially copy supported closed values; reject unsupported layouts and cycles. Never copy an RC header as ordinary bytes. Publish the packet through a synchronized queue, not a local managed pointer.
3. Import into the target domain, execute there, and export a success or failure packet. Reconstruct owned error identity, causes and suppression information on the receiver. If cancelled, exactly one owner drains each packet. Reclaim local managed values only in their domain.
4. Give each domain local allocation bookkeeping, string lookup, weak operations and error metadata. Coordinate shared module retirement, process resources and native services separately. A process-wide registry that remains non-atomic must never be accessed concurrently.

```opal
let builder = string_builder_new()
let job = start threaded fill_builder(builder)  # rejected: mutable local handle
```

Moving a uniquely owned flat buffer can avoid copying only if there are no observers, foreign aliases or incompatible allocator/finalizer obligations. A unique root does not prove unique descendants. Shared immutable backing storage needs a dedicated thread-safe lifetime with local handles; never relabel today's managed pointers as safe to share. These optimizations must preserve the observable behavior of isolated value transfer.

`standard.async` should offer `share_bytes(data)` for explicitly immutable shared backing with a thread-safe lifetime and domain-local views. Allow a one-time copy on conversion; charge retained backing until the last view drops. Sharing bytes does not share arbitrary records or provide synchronization for mutations. For eight independent scans of one file, compare eight full copies with eight views; when each worker needs only one eighth, partition before dispatch instead. Include transfer, destruction and memory bandwidth in timings.

### Costs to measure

Local reads and writes avoid atomic RC on every alias. Suspension can retain less memory than a whole stack, but every live capture still counts. At 256 bytes per frame, 100,000 suspended operations require about 24.4 MiB **before** application data, buffers and queue entries. This is arithmetic, not a measured frame size. A single retained 50 MiB input can outweigh all those frames.

Copying a 500 MiB input to eight workers can allocate another 4,000 MiB. Cap in-flight transfer bytes as well as job counts. Avoid submitting tiny jobs individually; partition large inputs into independent chunks. Locality restricts stealing, worker caches can fragment memory and releasing a large graph can delay the next continuation. Record per-worker queue depth, copied bytes, drop time and peak resident memory to identify these costs.

The target is competitive or better performance than Go on equivalent workloads, not a blanket speed claim. Compare release builds at equal core limits, payload sizes, cancellation policies, connection reuse and output checks. Measure single-worker overhead, throughput, peak RSS, allocations, p50/p99/p99.9 latency and scaling from one to all cores. Include direct awaits, start/join, 100,000 parked timers, HTTP traffic, bounded channels, skewed CPU jobs, large shared inputs and cancellation of a deep tree. Publish regressions as well as wins.

## Implementation phases

1. **Phase 1 — Local suspension.** Cold calls, async entry, direct await, labeled errors and results, suspension-aware RC, timers, `yield_now`, fairness and deterministic scheduling. Verify coordinator transitions and stdout backpressure. Start `weather-greeting` with Opalescent tests for greeting rules, sprites, virtual frame timing and async test execution.
2. **Phase 2 — Structured lifetimes.** `start`, obligation checks, explicit discard and cancellation, propagation, deadlines, `using`, `defer`, mandatory failure policies for fallible starts and batch combinators. Implement inherited runtime cancellation, capability summaries and safe-point lowering for local work. Verify cleanup under cancellation; reject unsupported deadline paths until their backends exist. Drive request mocks, cancellation, local-time and location adapters from weather tests.
3. **Phase 3 — Continuous work.** Streams, channels, replies, task groups, configurable limits, concurrent consumption, shutdown signals and task inspection. Demonstrate bounded memory on a never-ending source. Test the weather transition offline with scripted responses, a virtual timer and a fake frame sink. Reuse the existing terminal backend through the small output adapter for a local animation run.
4. **Phase 4 — Networking and storage.** TCP, port-zero discovery, checked UTF-8 frame decoding, async filesystem operations, atomic snapshots, and graceful server shutdown. Complete `small-database-mutations` first; then build the TCP `small-database-extended` fixture. Native blocking adapters may use bounded pools with owned raw packets; no arbitrary generated code on other workers yet.
5. **Phase 5 — Parallel execution.** Isolate registries, check transitive effects, implement packets, `threaded`, `map_threaded`, `run_blocking` and shared immutable bytes. Extend safe-point lowering to worker calls and verify isolation before enabling multiple domains. Then add explicit `isolated` process submission, cooperative grace, termination and reaping as a separate backend, not a prerequisite for local async.
6. **Phase 6 — HTTP.** Pooled clients, HTTP servers, streamed requests and responses, and HTTP parity for the extended database. Complete the live `weather-greeting` GET and opt-in visual run. Benchmark mixed reads, writes, slow consumers and cancellation. Run all three Opalescent suites offline.

## Acceptance examples for a future implementation

Use small positive and negative test projects, a virtual monotonic clock and a deterministic scheduler with replayable seeds. The following are observable requirements, not timing-dependent sleeps in tests.

| Exercise | Required observation |
| --- | --- |
| Construct a cold call with a logging argument and body | Argument logs once at construction; body logs only after start |
| Start two reads; complete the second first | Both in flight; outputs in await order; no lost result |
| Start fallible work without a policy, including via a named promise | Reject with both fixes; plain infallible `start` remains valid |
| Start with `propagate` but omit a declared leaf from the owner | Reject at start, not at await |
| Fail the second `start propagate` read while awaiting the first | Wake parent without completing the first read; cancel and join it, then report the second error once |
| Repeat with `start independent` on the second read | First wait remains pending; after completing it, recover locally with `guard await` on the second |
| Fail supervised database initialization while the owner waits for a connection | Render the original error once with the correct file and line for Origin, Supervised by and Interrupted wait. The wait is not the cause. Repeat without a pending wait and verify no stale wait site appears. |
| Propagate a failed read with a sibling still pending | Sibling cancellation and cleanup precede parent completion |
| Fail both children and a close operation | Primary identity preserved; suppressed failures in specified order |
| Settle three reads with a failing middle member | Last read completes; each outcome consumed exactly once |
| Break from a settled batch with unread elements | Diagnostic at exit identifies the unconsumed collection |
| Run 100 calls through a limit of eight | Peak active count at most eight; input order preserved |
| Wrap an uninterruptible dependency through an imported factory and callback | Deadline rejected with native call chain; wrappers and missing metadata cannot hide it |
| Replace a trusted binding with an unsupported version | Recheck callers or reject the incompatible reload before running |
| Cancel nested compute loops and recursion without explicit yields | Automatic checks unwind once, preserving borrows and shields; synchronous-only paths contain no polls |
| Cancel a trusted native operation during completion | Exactly one outcome, callback drained before storage release |
| Cancel queued and running uninterruptible `run_blocking` work without a deadline | Queued call never starts; running call retains storage until return and reports stalled shutdown |
| Attempt nested isolation through a callback or a native call with unknown process effects | Reject before launch with the transitive call path |
| Launch with a live listener and active terminal session | Child retains no listener or terminal handle; diagnostics cannot bypass coordinator policy |
| Request cancellation immediately after sync lease acquisition and async open | Registration precedes delivery; release exactly once even on registration failure |
| Cancel isolated work before launch, during grace and after grace | No launch, cooperative exit or forced exit respectively; reap every launched child, preserve parent cleanup and unrelated requests |
| Advance virtual time to just before and through expiry | No early timeout; one winner; cleanup joined even with a late callback |
| Hover over `timeout` in a direct await and a named cold operation | Both show the full deadline warning inline, including cancellation, joining cleanup, the five-second example and irreversible writes. |
| Hold cleanup behind a barrier at 5,000 ms expiry | Cancellation begins at expiry; advancing virtual time further does not release the caller. Release cleanup and observe one `TimeoutError`. |
| Delay the timer callback until after a completion at the deadline | Timeout wins exactly once; no late success |
| Propagate while a completed batch handle is unread | Unread failures survive in input order |
| Start an acquisition outside `using` | Diagnostic before code generation |
| Cancel during acquisition, after registration and during close | No close before acquisition, exactly one close after success |
| End a stream early while its channel is full | Sender wakes, producer joins, no dropped ownership edge |
| Retire a module with a suspended function | Original code remains pinned until final cleanup |
| Hover over `threaded` alone, after `start`, and after `await` | Each hover shows the complete keyword summary from the reference |
| Pass a builder hidden in a product or global to threaded code | Rejected before dispatch with a path to the unsafe state |
| Compare transfers with and without optimized buffer moves | Identical values and failures; no cross-domain RC operations |
| Cancel an infallible parent before its guard observes a failed child | Runtime report preserves the failure without inventing a checked error |
| Close a channel containing a reply sender; try sending nested unchecked work | Waiting client receives `ReplyMissingError`; unsafe payload rejected statically |
| Stop with a pending accept, a busy client and an idle keep-alive | Normal stream end, admitted reply drains, no new request executes |
| Run existing synchronous `print` and `println` fixtures; call both directly and through helpers from async code | Synchronous output is unchanged. Assert a compile error for each direct and aliased call naming `print_async` for `print` and `println_async` for `println`, with import and checked-await guidance. Indirect calls include the helper chain. Verify the suggested fixes compile. |
| Repeat the compiler diagnostic tests for every blocking output pair above and a terminal call without an async equivalent | Check the exact replacement, arguments, import and error handling for writes and flushes. The unsupported call gives a valid alternative without naming a nonexistent API. |
| Stall stdout and saturate the async writer, then resume it | Timers and peers progress. Both async print functions wait for capacity and full writes, preserving formatting and admission order without loss. A closed sink produces a checked error. |
| Revoke a queued application write's terminal lease | Fail with `SinkClosedError` without replaying bytes in a later session. |
| Change terminal state with queued diagnostics | No buffered output crosses the transition; drop states admit nothing |
| Discard cold work; cancel a running operation and a completed failure | No cold body, cleanup joined once, real failure observed; hover states all three limits on cancellation |
| Flood immediately ready awaits while a timer, socket and peer are ready | All progress within configured scheduler turns |
| Fill a channel and await its producer before draining | Snapshot identifies waits and capacity; idle listener alone triggers no cycle warning |
| Hold one accept open while a handler fails | Failure wakes the pump, closes the accept and joins active handlers |
| Saturate a configured stream limit then stop accepting | No over-admission, no retained result history, accepted callbacks drain |
| Run `small-database-extended` with two clients and drop a committed reply | Replies stay paired; committed row remains; no retry or silent rollback |
| Return from an async test with a live child or registration | Harness reports the owner and creation site, never a silent pass |
