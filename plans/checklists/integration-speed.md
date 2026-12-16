# Integration test runtime reuse

- [x] Isolate `integration-speed` at `2f61ffbb`. Parent's unmodified hook: 307 passed, 2 ignored in 281.40 s. Keep one low-priority job, serial test execution, unchanged hooks and timeouts.
- [x] Instrumented Linux baseline: 280.52 s, 279 embedded runtime compiles, 49 counter + 5 sanitized harness builds and 38 other filesystem-containing builds. Includes nested filesystem rerun. Measure via `cargo test --locked --offline -j 1 --features integration --test integration_e2e -- --test-threads=1` with the same pass-through `cc` logger and nice level 15.
- [x] `scripts/integration_runtime_reuse.sh` red: four compilations for four byte fixtures. Green: one runtime compilation and four fresh links per process, including concurrent first callers and a separate failed-compile/retry probe. Reuse only Linux host embedded object bytes; source links for CLI, standalone linker test and other targets unchanged. Full run 151.64 s, 270 object links plus 11 embedded compiles (including cold starts, CLI and source-link coverage); all 309 test names and outcomes identical. Extracted shared production final link and repeated the probe.
- [ ] Profile remaining C harness costs and address material duplication without merging translation units or testing modes.
- [ ] Repeat measurements, check exact pass/ignore inventory and full repository gates.
- [ ] Require four distinct models' approvals on the final implementation before merging into `async`.
