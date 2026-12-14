# Everyday helpers

- [x] User review and independent design review; resolve width, size and example findings.
- [x] Batch 1: red query fixture (`standard.string_starts_with` missing).
- [x] Batch 1: green native predicates, scalar searches, alias and boolean ABI; migrate CFC and database; document and refactor.
- [x] Batch 1: independent review and regressions. Private ABI names, native booleans for callbacks, crossed aliases and exact compiler diagnostics verified.
- [x] Batch 2: red transformation fixtures, empty-input precedence, guard and propagate.
- [x] Batch 2: green owned results, partial array rollback and allocation tests; migrate lexer, document and refactor.
- [x] Batch 2: independent review and regressions. Nested handling, temporary receivers, allocation rollback through 81 fields, import, unsigned widening and editor hints verified.
- [x] Batch 3: red array, large byte index, binary and strict metadata fixtures.
- [x] Batch 3: green runtime and compiler, NUL and policy migrations, document and refactor.
- [x] Batch 3: independent and cumulative review. Regressions for byte widths and formatting, nested arrays, impure and intrinsic aliases, reserved symbols and MSVC result pointers.
- [x] Audit all 30 signatures, imports, purity, editor metadata, examples and project diagnostics; rebuild CFC. Verify native CFC (10), database (60), workloads (2) and five MSVC fixtures under Wine.
- [x] Batch 3: submit binary, array and size helpers with review fixes to the full pre-commit checks.
