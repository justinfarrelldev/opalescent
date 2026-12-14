# cfc

- [x] Create line-count worktree and review language documentation.
- [x] Red: native workspace tests for CLI behavior, limits and exclusions.
- [x] Green: implement scanning and project-local configuration.
- [x] Refactor, run native tests and compare with the Bash checker.
- [x] Document PATH installation and verify from another directory.
- [x] Independent review and follow-up: special files, embedded NUL, `.rs` overrides and end-to-end CLI regression.
- [x] Repeat the full scan under ASan/LSan with dependencies installed, exercise 30 PATH runs and verify FIFO handling.
- [x] Build with the release compiler and pass all nine native tests.
