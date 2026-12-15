# Structured async: cold promises and isolated parallel work

**Status: proposal only.** The syntax, diagnostics and `standard.async` APIs below are not available in the compiler yet. Complete programs include an entry point; smaller examples assume the surrounding async function, imports and application helpers. A signature in a table describes a contract, not a new declaration syntax.

An async call describes work. `start` schedules it in the current scope. `await` obtains its result, starting it first if necessary. `threaded` marks a boundary across which only isolated work can pass. A promise is a single-use obligation to observe an outcome, **not a thread**.

In these examples `print` is diagnostic output, not a call to today's blocking C printing path. In async bodies the compiler must enqueue owned, formatted bytes for an independent output service without blocking or yielding. Preserve per-worker order and drain accepted output on orderly shutdown. Bound the queue, count dropped diagnostics at capacity and report loss at shutdown. For guaranteed delivery use a fallible awaited writer instead. Reject blocking print implementations reached indirectly through synchronous helpers.

## A first program

Read two files concurrently, without creating threads or abandoning the second read if the first fails:

```opal
import path_from from standard
import read_text from standard.async
import type FilesystemTextReadErrors from standard.errors

##
  Description: Display both documents in a predictable order.
##
entry main = async f(args: string[]): void errors FilesystemTextReadErrors =>
    let introduction = start read_text(path_from('intro.md'))
    let chapter = start read_text(path_from('chapter.md'))

    let first = propagate await introduction
    let second = propagate await chapter
    print(first)
    print(second)
    return void
```

Both reads become eligible to run before either wait. If the chapter finishes first, its result stays owned until the second await. If the introduction fails, propagation cancels any pending chapter read and joins it before exiting. An already recorded chapter failure is attached to the introduction error. To let both reads finish and handle each failure separately, use `all_settled` below.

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
| `start read_number(path)` | `StartedPromise<int32 errors FilesystemTextReadErrors, ParseError>` |
| `await read_number(path)` | Fallible `int32`; requires `guard` or `propagate` |
| `propagate await read_number(path)` | `int32` on success; transfer the original error otherwise |
| `yield_now()` | `Promise<void>` |
| `await yield_now()` | `void`, no domain error |

An async entry is the root scope. The runtime drives it until its children and cleanup have finished, then reports any unhandled entry error using the ordinary entry policy. There is no synchronous wait that blocks a scheduler worker. Synchronous code may construct and transfer cold promises; only async code can start or await them.

### Cold means the body has not run

```opal
let announce = async f(name: string): string =>
    print('Running {name}')
    return name

let demonstrate = async f(): void =>
    let pending: Promise<string> = announce('one')
    print('Prepared')
    let running: StartedPromise<string> = start pending
    print('Scheduled')
    let name = await running
    print('Finished {name}')
    return void
```

`Prepared` precedes `Running one`. Local `start` queues work without invoking the body inline or yielding, so `Scheduled` also precedes `Running one`. `Finished one` comes last. A worker running explicit parallel work may make progress immediately after submission.

Arguments evaluate left to right **now**, even when the body runs later. The cold promise owns the evaluated arguments, not pointers to the caller's variables:

```opal
let mutable name = 'first'
let pending = announce(name)
name = 'second'
let original = await pending
print(original)  # first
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
let left_read = start read_number(left_path)
let right_read = start read_number(right_path)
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
let show_number = async f(path: FilesystemPath): void =>
    guard await read_number(path) into number else err =>
        print('Could not load a number: {err}')
        return void

    print('Loaded {number}')
    return void
```

`await` only obtains the outcome. `guard` and `propagate` retain their normal checks, including strict guard handling. A fallible `void` operation uses no `into`:

```opal
guard await write_text(path, contents) else err =>
    print('Save failed: {err}')
    return void
```

### Labeled multiple returns

```opal
let read_pair = async f(a: FilesystemPath, b: FilesystemPath): left: string, right: string errors FilesystemTextReadErrors =>
    let first = start read_text(a)
    let second = start read_text(b)
    let x = propagate await first
    let y = propagate await second
    return left: x, right: y
```

```opal
let pending = read_pair(first_path, second_path)
let left: title, right: body = propagate await pending
print(title)
print(body)
```

The promise carries the ordered success shape plus labels in compiler metadata. Awaiting it requires ordinary destructuring or direct return forwarding. Labels cannot reorder fields and do not become ABI identity. This does not introduce a tuple type. Collection helpers initially accept only a single success value or `void`.

## One owner for every operation

Cold promises, started handles and unread settled outcomes are **consumed**, not copied. The checker tracks responsibility across branches, loop backedges, `break`, `continue`, returns and calls. A move invalidates the source. Normal paths must discharge every obligation; an unused binding or an underscore is not a discharge.

```opal
let report = async f(read: Promise<string errors FilesystemTextReadErrors>): void =>
    guard await read into text else err =>
        print('Read failed: {err}')
        return void
    print(text)
    return void
```

```opal
let pending = read_text(path)
await report(pending)  # ownership moves to report, which handles the read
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
let pending = start read_text(path)
if show_output:
    let text = propagate await pending
    print(text)
return void  # pending unobserved on the false path
```

```opal
let pending = read_text(path)
let running = start pending
let again = start pending  # use after move
```

```opal
let running = start read_text(path)
let again = start running  # expected a cold promise
```

```opal
let pending = start read_text(path)
let text = await pending  # unhandled FilesystemTextReadErrors
```

```opal
let pending = start announce('once')
let first = await pending
let second = await pending  # already consumed, even if the result was infallible
```

Diagnostics point to creation, the first move or consumption, and the offending use or unobserved exit. A missing `await` suggestion must also mention `guard` or `propagate` when required.

## Scopes, failure and cancellation

Every started child has a parent. Child completion does not interrupt a sibling. The parent observes failures at the chosen await sites. In the first program a slow introduction can delay observation of an already failed chapter. `start` is not an implicit group error handler.

On a propagated error or inherited cancellation, unwind each exited scope in this order:

1. Stop admitting ordinary children. Drop unstarted computations without executing their bodies. Request cancellation of all outstanding started children before joining any of them.
2. Join those children, including their cleanup. Record actual failures, not synthetic errors for children that cooperatively stopped. Before dropping unused successes, drain checked outcome collections even inside completed but unawaited handles. Attach every unread failure to the outgoing error or cancellation report in input order within that child. Only ordinary values with no remaining obligations can be discarded by RC alone.
3. Run registered cleanup in reverse registration order, keeping dependencies alive. Release remaining owned slots exactly once and publish the terminal outcome.

A normal return must already have consumed the children; it still runs cleanup. An error caught by `guard` is not by itself a scope exit. The handler must still account for other live promises if it recovers or returns normally.

The propagated error is primary. Additional child failures are suppressed in child creation order, then cleanup failures in execution order. Use the runtime's owned error identity and bounded suppression metadata. On a successful body the first failing cleanup becomes primary, so declared errors must cover fallible cleanup. On inherited cancellation keep cancellation as the control outcome and carry genuine child and cleanup failures to the cancelling owner for reporting; do not turn them into a successful result. Fatal runtime defects remain fatal.

### Deadlines and cooperative cancellation

Cancellation flows down the execution tree using the existing `standard.system` cancellation infrastructure. No token parameter is required on each helper. Ordinary `guard` cannot swallow parent cancellation. Check for cancellation at await boundaries, timer and I/O suspension, channel waits and explicit yields. A long compute loop must reach a safe point to cooperate. Never kill a native thread mid-operation.

```opal
import timeout, get from standard.async

let check_site = async f(url: string): void =>
    guard await timeout(get(url), 5000) into response else err =>
        print('Request failed or exceeded its deadline: {err}')
        return void
    print('HTTP status: {response.status}')
    return void
```

`timeout` accepts a cold operation and a duration in milliseconds. The monotonic clock starts when the wrapper starts, not when constructed. A negative duration produces `InvalidDurationError` before starting the child; zero expires immediately. A stalled connection that has not completed by the deadline produces `TimeoutError` from the wrapper. The original operation's declared errors remain possible. A response with HTTP status 504 is a response, not local timer expiry.

At the owner’s serialized completion decision, compare the monotonic clock with the deadline. A child result wins only strictly before the deadline. At or after it, expiry wins even if the timer callback is delayed; late failure is suppressed on the timeout. Ignore stale notifications after a decision. Expiry requests cancellation and joins before delivering the error, so five seconds is not an upper bound on cleanup time. Parent cancellation is not reclassified as a timeout. Cancellation cannot undo a write already accepted by another system.

## Resource lifetimes

`using` binds a resource with a known close operation. An async acquisition returning such a resource is legal only directly in `using … = propagate await …`; reject independent `start`, storage, batching and ordinary awaits of acquisitions. A native acquisition adapter must close any resource produced after cancellation and join that close before reporting cancellation. Successful acquisition registers the close before the next cancellation point. Failed acquisition registers nothing. Scope exit joins users before closing the resource. A resource, or cold promise borrowing its capability, cannot escape the owning scope. An exclusive resource cannot be lent to overlapping operations.

```opal
let copy_report = async f(source: FilesystemPath, output: FilesystemPath): void errors ReportErrors =>
    using reader = propagate await open_reader(source)
    using writer = propagate await open_writer(output)
    let text = propagate await reader.read_text()
    propagate await writer.write_text(text)
    return void
```

If the writer fails to open, the reader closes. If writing fails, the writer closes before the reader. `ReportErrors` must cover both open operations, reading, writing and both closes. A failed write remains primary even if both closes fail.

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
import all_settled, read_text from standard.async

##
  Description: Report each document independently, including missing files.
##
entry main = async f(args: string[]): void =>
    let documents = await all_settled([
        read_text(path_from('intro.md')),
        read_text(path_from('missing.md')),
        read_text(path_from('end.md'))
    ])

    for document in documents:
        guard document into text else err =>
            print('Document unavailable: {err}')
            continue
        print(text)
    return void
```

For completion times 100 ms (success), 200 ms (failure), 500 ms (success), the loop begins after 500 ms and sees success, failure, success. The failure is not thrown by the outer await. `guard document` extracts a completed outcome synchronously, following the existing guard idiom for weak handles. A settled `void` outcome uses `guard document else err =>`. No user-written variant dispatch is required.

The bracketed input above is a consuming batch literal in this context, not a copyable array of promises. Reject duplicate moves, mixed success types and aliases. The result is a single-pass checked collection of `SettledPromise<T errors E>` with the union of member errors. Iteration transfers one obligation per element. `continue` requires handling that element; `break` or normal return with unread elements is rejected. During exceptional unwind, attach unread failures to the outgoing failure or cancellation report. Do not silently discard them. A child stopped by group cancellation does not appear as a domain failure in a normally returned batch.

### Bounded work

```opal
import map_concurrent, get from standard.async

let check_sites = async f(urls: string[]): void =>
    let responses = await map_concurrent(urls, 8, get)
    for response in responses:
        guard response into page else err =>
            print('Unable to reach site: {err}')
            continue
        print('Status: {page.status}')
    return void
```

`map_concurrent` takes inputs and an async function, not started handles. Construct the next operation only when a slot opens. At most eight calls are active here. A statically positive limit is required for this initial form. Results follow the same checked settlement rules as `all_settled`. Limiting active calls does not bound the memory needed to retain every result; use streams for large or unbounded sources.

## HTTP requests

`standard.async` exports `get`, `head`, `options`, `delete`, `post`, `put` and `patch`. The first four take a URI string. The last three also require an `HttpBodyRequest` with a `body` field. The required field is `body: HttpBody`. `text_body(value: string): HttpBody` and `bytes_body(value: Bytes): HttpBody` produce owned payloads with media types. The request type is nominal: an unrelated record with a similarly named field does not qualify. `standard.async.http` supplies HTTP-specific constructors and types. URI validation and transport run when the promise starts.

```opal
import get from standard.async
import type HttpRequestErrors from standard.async.http

##
  Description: Print the status and size of the returned resource.
##
entry main = async f(args: string[]): void errors HttpRequestErrors =>
    let response = propagate await get('https://www.example.com')
    print('Status: {response.status}')
    print('Bytes: {response.body.length}')
    return void
```

A buffered `HttpResponse` has `status: int32`, `headers: HttpHeaders` and `body: Bytes`. Receiving a valid 404 or 503 is a completed exchange. `ensure_success()` explicitly checks for 2xx and may produce `HttpStatusError`. `text(): string errors InvalidUtf8Error, EmbeddedNulError, AllocationFailureError` validates the full byte sequence first, rejects even valid UTF-8 containing a zero byte rather than truncating it, then allocates the string. Use `body` for arbitrary bytes. Neither operation repeats the request.

```opal
let response = propagate await get(url)
if response.status is 404:
    print('No document at this address')
    return void
propagate response.ensure_success()
let text = propagate response.text()
print(text)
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

`HttpRequestErrors` must enumerate the backend's actual recoverable URI, resolution, connection, TLS, deadline, protocol, redirect and response-size failures. Keep status checks, decoding and serialization out of that set. Put finite limits on pool queues, redirects, buffered bytes and decompression. Verify certificates, do not forward sensitive headers across origins, and never automatically replay a non-idempotent write. Convenience calls reuse a runtime-managed connection pool. A cancelled exchange may return a connection to the pool only once the protocol state is safe for reuse.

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
let consume = async f(messages: AsyncStream<string errors MessageErrors>): void errors MessageErrors =>
    for await message in propagate messages:
        print(message)
    return void
```

For an infallible stream write `for await message in messages:`. For a bounded local channel, sending waits for room; closing the sender ends iteration after queued items drain. Closing the receiver wakes blocked sends with a typed error. A cancelled send must either commit once or return ownership to cleanup, never enqueue twice.

```opal
let publish_names = async f(sender: Sender<string>): void errors SendErrors =>
    defer sender.close()
    propagate await sender.send('Ada')
    propagate await sender.send('Grace')
    return void

let show_names = async f(): void errors ChannelErrors, SendErrors =>
    let sender, receiver = propagate channel<string>(1)
    let producer = start publish_names(sender)
    for await name in receiver:
        print(name)
    propagate await producer
    return void
```

Joining the producer **before** draining a capacity-one channel could deadlock. The sender is moved into the producer; the close registration retains the endpoint for cleanup without creating another open sender. The receiver is consumed by iteration. Scope cancellation wakes channel waits before joins. Structured ownership cannot prevent arbitrary protocol deadlocks.

Known blocking calls, including transitive calls through synchronous helpers, are forbidden on async workers. Use the async API when available. Otherwise submit a checked synchronous function and owned inputs to a separate bounded blocking pool:

```opal
import run_blocking from standard.async

let data = propagate await run_blocking(legacy_read_sync, path)
```

The call itself happens in the pool, not during argument evaluation. Isolation checks apply to the function, arguments, result and errors. Cancellation can remove queued work; an uninterruptible native call must finish before its storage is reclaimed. Never return a pointer into the caller's suspended frame to a blocking thread.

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

### Parallel submission and return

A bounded CPU pool owns independent execution domains. Local continuations stay with their owner. Idle workers can steal **not-yet-started transferable jobs**, not suspended frames. No worker blocks waiting for a free worker to run its child. Yield on queue pressure and keep servicing completions. Distribute independent work before building large local graphs.

```opal
import bytes_count from standard
import map_threaded from standard.async

let count_lines = f(data: Bytes): int64 =>
    let lf: uint8 = 10
    return bytes_count(data, lf)

let show_counts = async f(files: Bytes[]): void =>
    let counts = await map_threaded(files, count_lines)
    for count in counts:
        print(count)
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

### Costs to measure

Local reads and writes avoid atomic RC on every alias. Suspension can retain less memory than a whole stack, but every live capture still counts. At 256 bytes per frame, 100,000 suspended operations require about 24.4 MiB **before** application data, buffers and queue entries. This is arithmetic, not a measured frame size. A single retained 50 MiB input can outweigh all those frames.

Copying a 500 MiB input to eight workers can allocate another 4,000 MiB. Cap in-flight transfer bytes as well as job counts. Avoid submitting tiny jobs individually; partition large inputs into independent chunks. Locality restricts stealing, worker caches can fragment memory and releasing a large graph can delay the next continuation. Record per-worker queue depth, copied bytes, drop time and peak resident memory to identify these costs.

The target is competitive or better performance than Go on equivalent workloads, not a blanket speed claim. Compare release builds at equal core limits, payload sizes, cancellation policies, connection reuse and output checks. Measure single-worker overhead, throughput, peak RSS, allocations, p50/p99/p99.9 latency and scaling from one to all cores. Include direct awaits, start/join, 100,000 parked timers, HTTP traffic, bounded channels, skewed CPU jobs, large shared inputs and cancellation of a deep tree. Publish regressions as well as wins.

## Acceptance examples for a future implementation

Use small positive and negative test projects, a virtual monotonic clock and a deterministic scheduler with replayable seeds. The following are observable requirements, not timing-dependent sleeps in tests.

| Exercise | Required observation |
| --- | --- |
| Construct a cold call with a logging argument and body | Argument logs once at construction; body logs only after start |
| Start two reads; complete the second first | Both in flight; outputs in await order; no lost result |
| Propagate a failed read with a sibling still pending | Sibling cancellation and cleanup precede parent completion |
| Fail both children and a close operation | Primary identity preserved; suppressed failures in specified order |
| Settle three reads with a failing middle member | Last read completes; each outcome consumed exactly once |
| Break from a settled batch with unread elements | Diagnostic at exit identifies the unconsumed collection |
| Run 100 calls through a limit of eight | Peak active count at most eight; input order preserved |
| Advance virtual time to just before and through expiry | No early timeout; one winner; cleanup joined even with a late callback |
| Delay the timer callback until after a completion at the deadline | Timeout wins exactly once; no late success |
| Propagate while a completed batch handle is unread | Unread failures survive in input order |
| Start an acquisition outside `using` | Diagnostic before code generation |
| Cancel during acquisition, after registration and during close | No close before acquisition, exactly one close after success |
| End a stream early while its channel is full | Sender wakes, producer joins, no dropped ownership edge |
| Retire a module with a suspended function | Original code remains pinned until final cleanup |
| Hover over `threaded` alone, after `start`, and after `await` | Each hover shows the complete keyword summary from the reference |
| Pass a builder hidden in a product or global to threaded code | Rejected before dispatch with a path to the unsafe state |
| Compare transfers with and without optimized buffer moves | Identical values and failures; no cross-domain RC operations |
| Return from an async test with a live child or registration | Harness reports the owner and creation site, never a silent pass |
