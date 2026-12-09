# Perceus memory model checklist

- [x] Read language and memory-model requirements; identify inactive analysis and missing runtime reuse lowering.
- [x] Record baseline suite status (`/tmp/opal-perceus-baseline.log`): 1,842 library, 58 array, and 259 project E2E tests passed; no failures. The runtime-only commit repeated the E2E gate successfully.
- [x] Runtime: checked reuse, release old children iteratively, retain the 24-byte ABI and weak identity. Red regressions reproduced shared overwrite, child leakage, and premature decrements; all seven focused RC tests pass after refactoring.
- [ ] Compiler: binding-aware last-use / layout plan and real reuse lowering with fallback.
  - [x] Array literal Red/Green: the same-layout/alias/size fixture went from four to three allocations. A second red test with a parenthesized alias observed overwritten contents; retaining the alias fixed the result without compromising reuse.
  - [x] Array literal refactor: all eight active RC-store E2E tests passed; strict lint passed.
  - [x] Array literal atomic commit `096734a` passed the unchanged hook (260 E2E tests).
  - [x] Isolated array reassignment TDD: a loop reads its old array on the RHS and then reuses the slot (4 → 1 allocation; all 58 array tests passed).
  - [x] Isolated string interpolation TDD: equal-sized reconstruction reuses its donor, while an outstanding weak reference blocks reuse and correctly expires.
  - [x] Combined reconstruction regression: string reassignment recycled one buffer but leaked its reference until the store transferred ownership (1 allocation / 0 frees → 1 allocation / 1 free); all 11 focused Perceus projects then passed.
  - [x] Reconstruction `c63be7c` and operand-lifetime fix `5cda31e` cleared the unchanged hook (270 project E2E tests). Self-interpolation previously read a zeroed operand; it now pins operands through both formatting passes.
  - [x] Isolated nominal reuse: record updates and adjacent construction perform three verified renewals; switching compatible sum variants installs a new child-drop callback and balances the heap.
  - [x] Isolated functional append: 5 allocations → 3, preserving a shared array and releasing owned nested values.
  - [x] Isolated observed fallbacks no longer end weak-observed array/string lifetimes prematurely.
  - [x] Branch-local last use reduced allocated arrays from five to four while preserving the untaken branch and a binding live at the merge. Only exactly-once scopes inherit donors; backedges do not.
  - [ ] Gate and commit the combined reuse changes; continue loop and alias-provenance audit.
- [ ] Compiler: audit owned parameter entry, assignment, and drop on all paths; audit borrow lowering and escape rules.
  - [x] Red/Green regressions for plain application borrowed parameters, aliased inter-module borrowed calls, and rejection of overlapping mutable/readonly arguments. Direct borrow does not copy the array.
  - [x] Borrow ABI commit `0a97d82` cleared the unchanged hook (262 E2E tests).
  - [x] Owned-array parameter red/green: four allocations and one leaked temporary became two allocations with neither leaked. The regression also covers an alias assigned back to its original binding. Commit `5fc8963` passed the unchanged hook; isolated full suite passed 263 E2E and 58 array tests.
  - [ ] Verify all other escape rules and owned-parameter RC paths.
- [ ] Audit/test arrays, strings, user-defined heap types, weak references, deep drops, and callback lifetime across modules.
  - [x] String ABI/work-list red/green: managed strings now carry the common RC header and aggregate callbacks enqueue string children. Raw FFI adoption propagates the new pointer. Isolated full suite passed (1,847 library, 58 array, and 260 E2E tests).
  - [x] String ABI commit `605b329` passed the main-worktree hook (263 E2E tests).
  - [x] Isolated weak-reference red/green tests cover live and dead array referents, handle aliases, managed and static strings, and expression-form guard ownership.
  - [x] Weak-reference commit `12e1006` passed the unchanged hook (265 E2E tests).
  - [x] Guard-subject TDD covers ordinary and fallible calls returning weak handles, invalid targets through aliased imports, successful upgrades, and expiration with no leaked handles. The fallible expression form previously typed the output as the referent instead of the handle; all 13 focused cases now pass. `1961a7a` passed the unchanged hook (272 E2E).
  - [x] Isolated product ownership red/green: the real compiled project went from one leaked child array plus its product to zero live heap bytes. The nominal changes are in `/tmp/opalescent-perceus-strings`.
  - [x] Borrowed projection returns retain ownership: regression observed `[92]` from a competing allocation instead of the returned `[22]` before the fix. The fixed fixture keeps both values distinct. Generated nominal array drops enqueue their managed elements.
  - [x] Native sum regression went from a leaked selected variant and its array to no live heap allocations; branch refinement takes a separate owned reference.
  - [x] `43ec5ef` passed the unchanged hook: 1,849 unit and 267 project E2E tests passed.
  - [x] Hot-reload callback lifetime: `6a4db13` pins the defining module through invocation and reuse, passes the four hot reload integration cases, ASan/UBSan native probe and full commit hook.
  - [ ] Nominal reuse full gate, native test-artifact parity, and remaining lifetime paths.
- [ ] Keep baseline test projects working; run focused and full gates.
- [ ] Thorough self-review and matching independent Sol conformance reviews.
- [ ] Atomic commits through unchanged hook; clean every five Cargo builds.

Build cadence: track Cargo invocations per target. Clean after each fifth build or before a multi-build hook that would cross the threshold. Failed lint gates and discarded experimental targets are cleaned before retrying. The four-build hook does not replace the final explicit feature-combined test suite.
