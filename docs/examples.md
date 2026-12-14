# Programs to try

Use the [compiler setup](../README.md#try-it-locally) first. Run these commands from the repository root with the `opal` alias. To try a different project, change the directory name.

```bash
opal run test-projects/hello-world/src/main.op
(cd test-projects/multiple-returns-cross-module && opal run)
opal test --root test-projects/native-testing-basic
```

| Start with | What to look for |
| --- | --- |
| [Hello world](../test-projects/hello-world/src/main.op) | Change the name inside the string. |
| [Iterative Fibonacci](../test-projects/fib-iterative/src/main.op) | Follow the two values that change on each loop. |
| [Simple quiz](../test-projects/simple-quiz/src/main.op) | Compare forwarding an input error with retrying a bad guess. |
| [Array map](../test-projects/array-map/src/main.op) | Change the multiplier captured by the callback. See [more array examples](arrays.md). |
| [Multiple returns](../test-projects/multiple-returns-cross-module/) | Follow a labeled result across two files. |
| [Native tests](../test-projects/native-testing-basic/tests/addition.test.op) | Add another pair of inputs and run the suite. |
| [Game of Life](../test-projects/game-of-life-full/) | Explore a larger project with a types file, rules and terminal rendering. Stop it with Ctrl+C. |

## Why are there so many directories?

These are also regression inputs for the [Rust tests](../tests/). Not every directory is a standalone example. Some deliberately fail to compile or produce an error, some require a test harness, and others modify files or run until interrupted. Read the source before running unfamiliar fixtures; don't run the whole directory as a batch.

For a new example, keep it focused on one behavior. Include `opal.toml` and `src/main.op` for a runnable project, and document any setup and expected output. Build output belongs in `target/`.
