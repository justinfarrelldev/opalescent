# Perceus production hardening

- [x] Read language guides, spec and full-perceus acceptance matrix. Isolate 2d25cc0 in ignored worktrees/perceus-full-fixes.
- [x] `scripts/perceus_stack.sh`: baseline signal 11 (139) → one million record/projection iterations complete on 1 MiB stack, including after removing Python from the test. One shared fixed-slot pass before application and native verification, no dynamic alloca sites. Hook up to sanitizer gate. Build cycle 1: compiler + focused E2E.
- [ ] Separate retirement from reuse; localize weak observation and preserve observable lifetime.
- [ ] Strengthen binding identity, ownership schedules and emitted cleanup checks; cover compound control flow, temporaries and errors.
- [ ] Improve reuse selection and measure allocation/retention behavior and overhead.
- [ ] Run unchanged hook, arrays, hot reload, native tests, instrumented inventory, sanitizer and both stress tests; document evidence and contracts.
- [ ] Independent GPT-6.3 Astra production readiness review; resolve findings and rerun affected gates.
