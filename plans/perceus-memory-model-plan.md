# Perceus memory model implementation

Normative contract: `language-spec/requirements/memory-model.md`. Track evidence in `checklists/perceus-memory-model.md`.

1. Capture the unmodified integration-suite baseline. Keep working projects passing.
2. Make the runtime reuse transition preserve the 24-byte header and iterative child disposal, reject incompatible layouts and shared/weak-observed storage, and test each case before changing code.
3. Integrate ownership/liveness planning with code generation. Lower compatible last-use drop/allocation pairs into reuse with a normal release/allocation fallback. Exercise emitted IR, allocation counts, value semantics, control flow, and borrowed/shared/weak cases with minimal projects.
4. Audit the remaining memory-model contracts: owned and borrowed parameters, exits and assignment, strings and aggregate fields, weak references, iterative destruction, and drop-callback lifetime across module boundaries. Add and fix regressions with red–green–refactor.
5. Rerun the integration baseline and focused checks. Conduct a thorough self-review and multiple independent Sol reviews using the same prompt; resolve findings and rerun gates. Make atomic commits via the unchanged pre-commit hook. Clean Cargo output after each group of five builds.
