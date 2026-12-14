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
- [ ] 5a Contracts updated; independent implementation review, findings and reruns.
- [ ] 5b Hook library, E2E, extension and build gates.
- [x] 5b Array + hot reload suites (58 + 4); both Linux opt-in stress cases passed.
- [ ] 5b Native project, unsuppressed sanitizer and final audit.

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
- [ ] Independent re-review and final full gates.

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
- Hook stopped before builds on functions_call.rs length, then on two obsolete lint expectations after unifying parameter and capture binding. Removed the obsolete expectations. Next full hook starts at zero.
