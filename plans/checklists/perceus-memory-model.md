# Perceus memory model checklist

- [x] Read language and memory-model requirements; identify inactive analysis and missing runtime reuse lowering.
- [x] Record baseline suite status (`/tmp/opal-perceus-baseline.log`): 1,842 library, 58 array, and 259 project E2E tests passed; no failures. The runtime-only commit repeated the E2E gate successfully.
- [x] Runtime: checked reuse, release old children iteratively, retain the 24-byte ABI and weak identity. Red regressions reproduced shared overwrite, child leakage, and premature decrements; all seven focused RC tests pass after refactoring.
- [ ] Compiler: binding-aware last-use / layout plan and real reuse lowering with fallback.
  - [x] Array literal Red/Green: the same-layout/alias/size fixture went from four to three allocations. A second red test with a parenthesized alias observed overwritten contents; retaining the alias fixed the result without compromising reuse.
  - [x] Array literal refactor: all eight active RC-store E2E tests passed; strict lint passed.
  - [x] Array literal atomic commit `096734a` passed the unchanged hook (260 E2E tests).
  - [ ] Support compatible assignment/other allocation sites, model owned parameters and branch/loop lifetimes, and close alias-provenance gaps.
- [ ] Compiler: audit owned parameter entry, assignment, and drop on all paths; audit borrow lowering and escape rules.
  - [x] Red/Green regressions for plain application borrowed parameters, aliased inter-module borrowed calls, and rejection of overlapping mutable/readonly arguments. Direct borrow does not copy the array.
  - [x] Borrow ABI commit `0a97d82` cleared the unchanged hook (262 E2E tests).
  - [x] Owned-array parameter red/green: four allocations and one leaked temporary became two allocations with neither leaked. The regression also covers an alias assigned back to its original binding. Commit `5fc8963` passed the unchanged hook; isolated full suite passed 263 E2E and 58 array tests.
  - [ ] Verify all other escape rules and owned-parameter RC paths.
- [ ] Audit/test arrays, strings, user-defined heap types, weak references, deep drops, and callback lifetime across modules.
  - [x] String ABI/work-list red/green: managed strings now carry the common RC header and aggregate callbacks enqueue string children. Raw FFI adoption propagates the new pointer. Isolated full suite passed (1,847 library, 58 array, and 260 E2E tests).
  - [x] String ABI commit `605b329` passed the main-worktree hook (263 E2E tests).
  - [x] Isolated weak-reference red/green tests cover live and dead array referents, handle aliases, managed and static strings, and expression-form guard ownership.
  - [ ] Weak-reference full integration gate and atomic commit (isolated worktree `/tmp/opalescent-perceus-codegen`).
  - [x] Isolated product ownership red/green: the real compiled project went from one leaked child array plus its product to zero live heap bytes. The nominal changes are in `/tmp/opalescent-perceus-strings`.
  - [ ] Refactor and verify nominal ownership through parameter/return, aggregate-field, array-element, assignment, sum, and native paths.
  - [ ] Nominal reuse, all remaining lifetime paths, and hot-reload callback lifetime.
- [ ] Keep baseline test projects working; run focused and full gates.
- [ ] Thorough self-review and matching independent Sol conformance reviews.
- [ ] Atomic commits through unchanged hook; clean every five Cargo builds.

Build cadence: counting invocations per target, ran `cargo clean` after each group of five; also cleaned before the array commit hook to avoid passing the threshold inside it. Main-target builds since the last clean: four (string commit hook). Each isolated target has its own red/green logs and fifth-build clean. Nested suite rebuilds used temporary target directories.
