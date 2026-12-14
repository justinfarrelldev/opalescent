# cfc performance

- [x] Profile installed cfc: 167,585 failed loader calls, 1,092 Rust opens.
- [x] Red/green/refactor executable callback fast path while testing real module retirement.
- [x] Red/green/refactor byte counting and single-read cfc, including NUL and non-UTF-8.
- [x] Compare isolated variants, verify reports, ownership tests and sanitizer runs.
- [x] Independent review and follow-up: reproduce and fix implicit Bytes operand lifetime; 58 inventory probes clean. Findings reported in chat.
