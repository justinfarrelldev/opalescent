# Full Perceus — implementation and verification

- [x] Read the language requirements and guides. Isolate `full-perceus` from main.
- [x] Red: reproduce interpolation, propagated result, temporary array, record, bytes, filesystem and borrowed-parameter allocation failures with native counters and unsuppressed LSan on 3099dde.
- [ ] Integrate and verify existing local ownership/ABI, active liveness, weak handle, aggregate, edge cleanup, callback pinning and reuse work against current main.
- [ ] Strict centralized accounting, live/peak totals, intermediate checkpoints and unsuppressed generated-program sanitizer gate.
- [ ] Unified producer ownership and cleanup for expressions, fallible results, scopes, calls, arrays, nested ADTs, guards, loops, multiple returns, imports and native code.
- [ ] Deterministic Bytes, filesystem paths, metadata, permissions, builders, clocks and output handle cleanup, including failures and containers.
- [ ] Constant-time string ownership, reference ABI, weak lifecycle, cycle policy, reusable payloads and drop fast path.
- [ ] Verify backwards liveness, last-use release, branch balancing, loop fixed points, move/retain elimination, edge obligations, IR and fallback allocation counts.
- [ ] Normalize OOM contracts; document runtime threading, ABI, resource and memory guarantees.
- [ ] Run project regression matrix, stress, existing suites, sanitizer checks, unchanged hooks, independent review and final audit.
