# Full Perceus progress

IDs refer to the authoritative fixture and threshold matrix in `../full-perceus.md`. For implementation changes append red observation → green measurement → refactor/rerun evidence before ticking; for prerequisites, docs and verification items record completion evidence or command results. See imported `perceus-memory-model.md` only for historical red evidence, not current acceptance.

- [x] Read guides/specs; isolate full-perceus; reproduce 3099dde failures in the matrix.
- [x] Integrate 859eadc with 3099dde: c01183a unchanged hook passed (1,852 library and 293 E2E). Independent clarity review 80ddc459: both documents unambiguous.
- [x] 1a Clamped histories and omitted backing storage → strict linker inventory plus logical kinds. Negative controls and identical live/peak/block/kind checkpoints passed; added explicit counts after missing handle counters failed (2,000 stdout, 1,000 clocks).
- [x] 1b Removed suppressions; direct ASan/LSan control detected leak. Two successful script runs (11 array, builder, two counter groups, 35 store, 5 call, 12 scope); rerun after review.
- [x] 2a Assignment loop project. 1,000 leaks each → 3/3 interpolation and 1,000/1,000 propagated; unified assignment provenance; inventory rerun zero live bytes.
- [x] 2b Argument loop: 1,000 leaked → 1,001/1,001 arrays; ref 1,002 → 2. Combined 1,002, balanced; borrowed IR no RC/materialization; imported borrows in Perceus E2E.
- [x] 2c Record loop 79,000 bytes → zero. After operand and interpolation fixes compiler-owned-string-semantics 3 live → zero; nested product/sum tests pass.
- [x] 2d Discards, held arguments, partial results and error edges: imported fixes and shared provenance passed 35 store and 5 call cases.
- [x] 2d Iteration, guard, return and lexical shadow cleanup: 12 scope and 33 Perceus E2E passed.
- [x] 2e Borrow aliases, escapes and native/import ABI: checker, project execution and native tests passed in integration hook and focused reruns.
- [x] 3a Bytes 3 live → zero in roundtrip; resource loop holds file and hex bytes in an array, zero blocks left.
- [x] 3a Path showcase 13 arrays live → zero. Read/list/metadata failures accumulated per batch → C boundary adopts errors and forwards owning slots; 3,000 balanced payloads, 247 peak bytes.
- [x] 3b Resource loop: 2,000 builders until exit, 1,000 leaked clocks → RC handles and fallible constructor inference. Four equal 250-iteration batches, 4,966 peak bytes and zero live at return.
- [x] 3b Builder failure and retry. Finish exited on injected failure → fallible duplicate; push and finish retry passed in sanitized C fixture.
- [x] 3c Replaced linear registry with resizing hash table. 8,192 string probe 283 ms → 43 ms locally, then passed ASan with raw adoption and static no-op.
- [x] 3d Leaf release exited on injected failure → inline stack leaves fault armed. Leaf, strings, builder and bytes-oom controls passed via sanitizer; deep structure balanced and spill OOM tests passed in library run.
- [x] 3d Hot-module pinning through reuse and queued disposal: extended retired-library host to enqueue replacement, 4 hot-reload cases passed.
- [x] 3e Weak lifetime, upgrade, expiration, invalid operand and observed fallback pass. Added descendant regression: premature expiration → child 42 with zero live blocks using conservative callback-owner retention.
- [x] 4a Reverse slot liveness and loop convergence: premature and duplicate plans rejected; 33 Perceus projects passed including branch (4,4,0), shadow and iterator tests.
- [x] 4a IR exposed redundant alias retain and late cleanup → moved immutable same-frame aliases and emitted eligible dead-slot drops; focused IR test passed.
- [x] 4b Allocator IR contains a reuse donor; 4 focused library tests and 33 Perceus E2E passed including exact allocation tuples for append, record update, string, sum and array reuse.
- [x] 5a Contracts updated; independent reviewer 203494f7 returned OK after the exceptional-exit correction, with no open findings. Both active documents confirmed unambiguous.
- [x] 5b Commit gate: c985d88 passed the unchanged hook (1,856 library and 293 E2E tests passed, zero failures; extension frozen install, lint, tests and compiler build passed).
- [x] 5b Array + hot reload suites (58 + 4); both Linux opt-in stress cases passed.
- [x] 5b Native project 3/3; unsuppressed sanitizer and backing inventory passed. Original allocation and output assertions in both integration files remain byte-identical to 859eadc.

## Review corrections (609df85d; both documents confirmed unambiguous)

- [x] Borrowed args, duplicated loop breaks and clear/pop aborted before fixes; explicit frame ownership, provisional shares and transfer stores pass inventory.
- [x] Filter, inline zip and receiver rebind triggered ASan use-after-free; retained selected children, recursively visited inline fields and held operands. All six focused projects now pass direct inventory.
- [x] Guard typing and undefined filesystem payloads: repeated guard failure increased inventory → success-only ABI conversion, poisoned failure slots and discard cleanup. Guard-array prints 1 1; 44 projects balanced.
- [x] Owned error identities, retained attachments and metadata: return-owners leaked 22 bytes before conversion, zero after. Host drops originals before inspecting retained attachments. Generated inspector leaked per batch → Error uses string identity cleanup; 3,000 host calls now balanced.
- [x] Nominal, reuse, weak and string allocation failure injection all terminate with checked diagnostic, replacing unchecked nulls/traps.
- [x] Per-frame obligations, exit and merge checks: former verifier missed empty schedules; two negative-plan tests passed, including missing release, duplicate consumption and invalid joins.
- [x] Expanded ASan groups, direct project inventory and checkpoints passed before second review. Reviewer 6e28288e confirmed both documents unambiguous and identified remaining issues below.

## Second review corrections

- [x] Invalid raw split guard PHI → normalized split lists at the ABI, including bound, discarded, empty fallback results. Split fixture prints 2 0 with zero live storage.
- [x] Reduction returned 101 rather than 11 and identity map returned overwritten text → protect mutable receiver, own callback outputs and drain prior accumulators. Callback project prints 11 word 42 seed 1 seed 1234 with zero live storage.
- [x] Inline Pair in product and mutable clear each panicked on struct-to-pointer conversion → shared recursive traversal. Nested 24-byte zip uses LLVM alignment for allocation, access and drop; all three cases balanced (548 peak bytes).
- [x] Immutable borrowed index no longer snapshots: indexed and length IR both contain no RC calls or array allocation. Effectful mutable receiver project still passes.
- [x] Former verifier missed missing after-edge transfers. Lowering and verification now share statement actions, conditional donors and backedge checks. Focused 5 library + 33 E2E passed; added full-plan mutation case for next hook.
- [x] Independent review 04951fd8 confirmed both documents unambiguous, including the revised verifier; three additional findings are tracked below.

## Third review corrections

- [x] Ordinary immutable array slots reborrowed mutably returned 101 instead of 12 in indexing and reduction. Elide snapshots only for registered readonly parameter addresses, including native lowering. Both receiver projects now return 12 and balance storage.
- [x] Guarding a managed Pair panicked on field zero. Reassemble flattened success fields in both guard forms and permit Pair annotations. Discard, project and pass popped inline values through typed ownership. Pair consumers print first 2 twice and second 1 once. All 47 projects passed direct ASan inventory, Pair peak 888 bytes and zero live.
- [x] Review ff4aa4f6 confirmed the three corrections and clarity of both documents, then identified the additional cases below.

## Fourth review corrections

- [x] Parenthesized and projected Pair guards failed with a pointer-only retain. Both forms now infer the semantic result through wrappers. Returning Pair through identity uses declared fallibility, not the trailing pointer. Pair consumer prints both projected second fields, zero live bytes.
- [x] Guard inside array construction leaked 99 bytes. Separate provisional transfers from named owners on successful construction; nested guard project now balanced.
- [x] Error[] before nested rows leaked 474 bytes. Use registry-aware child hooks for both retention and destruction; nested array inventory now balanced. Reverse declaration order covered by guard-array.
- [x] Split array materialization fault terminated instead of returning AllocationFailureError. The managed adapter releases all segments and the raw list on failure. One-shot fault returns fallback length 1, then succeeds and leaves zero live bytes.
- [x] Review faf297d5 confirmed all five fixes and clarity of both documents. Follow-up findings below.

## Lexical visibility review

- [x] Nested fallback bindings failed LLVM dominance verification, and `print(nested)` after array construction reported unknown variable. Separate lexical fallback and synthetic operand frames now publish names only in lexical scopes. Verified both outcomes and later reads: `fallback:7 f a 1 1`.
- [x] `finish_construction` now removes transferred slot metadata. Independent review c95430c2 confirmed the three corrections and both documents unambiguous. It identified two more cases, below.
- [x] Repeated condition guards leaked 90 bytes. Initialize stable storage before the first jump and replace its share on each evaluation. False and break exits preserve `a` and `f` respectively. Iterable snapshot used to remove `iter_name`; now reads `iter: fallback:7` after loop exit.
- [x] Native guard captures failed with unknown variable `letter`. Use synthetic scopes for assertion operands and preserve the polling preheader. Added string and array capture fixture; all three native cases passed.
- [x] Review 5eb560fd confirmed normal repeated evaluation, iterable and assertion fixes, and both documents unambiguous. New `condition-exit` project reproduced 90 live bytes propagating before the second guard result. Clear the previous share at header entry before any operand can fail; preserve false and break results. Direct ASan inventory: `condition-exit` returns -1, peak 189; `guard-expression-owners` peak 621; both zero live bytes, blocks and RC.
- [x] Isolated counter harness failures to clang 14 ASan with PIE (10 of 40 executions signalled versus 0 of 40 non-PIE). Match direct inventory links without suppressions or retries.
- [x] Final independent review OK (203494f7); all standalone gates passed. Commit gate recorded under 5b.

## Cargo build/clean ledger

- Integration hook: three builds from fresh tree, clean removed 3.9 GiB (lint-only checks excluded).
- Resource cycle: build + combined tests (58 array, 4 hot reload, 293 E2E passed; 2 native record cases separately), clean removed 2.6 GiB.
- Lint-only identical match arms fixed; sanitizer script (2) + red IR test (1); clean 3.1 GiB.
- Liveness test compile failure (1), corrected Rust compatibility and reran (2); clean 1.9 GiB.
- Sanitizer (2) + opt-in stress (cached test invocation, 2 passed in 136.83 s); clean 3.1 GiB. Lint-only arithmetic/test placement fixed.
- Array/hot-reload + corrected combined liveness tests (first rejected multi-filter invocation did not build), clean 2.5 GiB.
- Module teardown: 161 bytes at exit → zero after explicit root drain. Sanitizer built twice, stopped on new unsupported temporary record projection. Fixed receiver inference and promoted projected ownership, rebuilt (3), clean 3.1 GiB. Reran inventory from saved compiler after clean; record peak 333 bytes, zero remaining. Native record ownership: two passed.
- Implementation hook failed on three library tests: standalone header order and missing guard fixture runtime linkage. Focused retry passed 4/4; two builds, clean 2.3 GiB.
- Two review builds (container fixes, then ABI/managed errors), clean 1.3 GiB. Full 43-project inventory passed before fault controls.
- Expanded sanitizer script (2 builds) passed 43 projects, fault controls and all instrumented groups. Combined suite (3rd build): 1,855 library passed, editor conformance failed because raw adoption lost the cell-count result. Clean 3.4 GiB.
- Preserve non-list success fields → editor conformance and two verifier tests passed. Separate serialized array/hot-reload suites 58 + 4 passed. Third build covers inline Pair within a nominal (previously panicked during drop lowering); 44 projects balanced. Clean 2.8 GiB.
- Sanitizer (2) stopped at newly added mutable clear of inline pairs. Stress (3) passed both cases in 136.77 s. Clean 2.9 GiB.
- Callback/split/inline fixes: compiler build and 46-project inventory passed; combined verifier + Perceus tests (2); serialized array/hot-reload (3) passed 58 + 4, native record tests 2/2. Clean 3.4 GiB.
- Hook stopped before builds on functions_call.rs length, then on two obsolete lint expectations after unifying parameter and capture binding. Removed the obsolete expectations. Hook produced 3613269. After session restart the target directory was absent; previous temporary gate logs are not counted as final evidence.
- Baseline compiler, first Pair guard fix (annotation rejected), corrected Pair annotation and all consumer cases: three builds, clean 1.3 GiB. Lint-only ignored conversion error corrected. Sanitizer (2) passed all 47 projects and all selected groups; native 2 passed, stress (3) both passed in 136.68 s. Clean 3.3 GiB.
- Fourth review fixes built, direct inventory passed including one-shot split fault. Line-limit refactor narrowed public reexports accidentally: two test compilations rejected, clean 2.4 GiB. Restored public exports. Lint and 58 array + 4 hot reload + 5 focused library and 33 E2E tests passed; clean 2.5 GiB. Sanitizer passed 47 projects and all seven test groups; native record tests 2/2. Stress (third build) both passed in 136.67 s, clean 3.1 GiB.
- Lexical guard corrections: lint passed, 58 array + 4 hot reload and 2 native tests passed, two sanitizer builds passed all groups. Clean 3.4 GiB.
- Repeated guard corrections: lint requested simpler conditional initialization; separated ordinary initialization from repeated replacement. Serialized array/hot reload and native tests passed. Two sanitizer builds: all 47 inventories passed, counter harness signalled. Clean 3.2 GiB. Lint recheck requested if-let instead of match, addressed with the exceptional-exit refactor.
- Exceptional-exit correction: lint passed, serialized array/hot reload 58 + 4 and native 3 passed. Second build: both opt-in stress tests passed in 136.71 s. Clean 1.9 GiB.
- Final sanitizer cycle (two builds): all 48 projects in script order including six batch probes; 49 balanced inventories including injected split failure. Runtime controls, 11 arrays, builder, both counter groups, 35 store, 5 call and 12 scope tests passed. Clean 2.9 GiB.
- First correction hook stopped after the library build: native project assertion expected two passes despite the new third case. Updated the exact count to three; focused second build passed 1/1. Clean 2.3 GiB.
- Correction commit c985d88: hook retry passed from zero; two test builds and one final build followed by immediate clean (4.0 GiB). Reviewer d923e4a0 confirmed the test-only correction, both documents unambiguous and no remaining implementation blockers. The status note is resolved by the successful commit and cleanup above.
