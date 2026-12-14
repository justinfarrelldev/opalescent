# Native callback and guard fixture naming

- [x] Confirm the focused guard regression fails before the fixture rename (missing fixture).
- [x] Rename the compiler's native callback reference type without changing lowering.
- [x] Rename and clarify the guard propagation fixture and its live documentation.
- [x] Run focused tests and review the diff for completeness.
- [x] Obtain an independent code review and address findings (use a nonzero fallback so the regression test distinguishes fallback from the zero-initialized return value).
