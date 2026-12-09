# Perceus memory model checklist

- [x] Read language and memory-model requirements; identify inactive analysis and missing runtime reuse lowering.
- [ ] Record baseline suite status and failures (`/tmp/opal-perceus-baseline.log`).
- [x] Runtime: checked reuse, release old children iteratively, retain the 24-byte ABI and weak identity. Red regressions reproduced shared overwrite, child leakage, and premature decrements; all seven focused RC tests pass after refactoring.
- [ ] Compiler: binding-aware last-use / layout plan and real reuse lowering with fallback.
- [ ] Compiler: audit owned parameter entry, assignment, and drop on all paths; audit borrow lowering and escape rules.
- [ ] Audit/test arrays, strings, user-defined heap types, weak references, deep drops, and callback lifetime across modules.
- [ ] Keep baseline test projects working; run focused and full gates.
- [ ] Thorough self-review and matching independent Sol conformance reviews.
- [ ] Atomic commits through unchanged hook; clean every five Cargo builds.

Cargo invocations since the goal was requested: 5 (baseline plus runtime red/green cycles). The fifth-build clean follows the baseline runner's exit so it cannot remove its binaries.
