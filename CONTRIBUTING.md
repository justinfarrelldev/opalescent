# Contributing to Opalescent

A clearer diagnostic, a smaller example or a correction to a guide is a useful first contribution. You don't need to learn the whole compiler. Start with the [first program](README.md#try-it-locally), then follow one change through the relevant test.

## Setup

To build the compiler, install stable Rust with [rustup](https://rustup.rs/) (edition 2024), LLVM 14 development libraries and a C toolchain. On Debian/Ubuntu with LLVM 14 packages:

```bash
sudo apt-get update
sudo apt-get install build-essential clang-14 llvm-14 llvm-14-dev libclang-14-dev pkg-config
export LLVM_SYS_140_PREFIX=/usr/lib/llvm-14
```

On other hosts, point `LLVM_SYS_140_PREFIX` at the directory containing `bin/llvm-config` for LLVM 14. On macOS with Homebrew LLVM 14 already installed, use `export LLVM_SYS_140_PREFIX="$(brew --prefix llvm@14)"`.

From the checkout root:

```bash
cargo build --locked
alias opal="$PWD/target/debug/opalescent"
opal run test-projects/hello-world/src/main.op
```

The alias lasts for this shell. Rebuild after editing Rust or the embedded C runtime. For a release build use `cargo build --release` and change the alias to `target/release/opalescent`.

## Follow a first change

Suppose a function declaration parses incorrectly. Open [the parser tests](src/parser/tests.rs), find `test_simple_function_parsing`, and run it:

```bash
cargo test parser::tests::test_simple_function_parsing
```

Add a small case that reproduces the problem. Run it to see the failure, make the smallest fix and run it again. Refactor with the test green. For a new language feature, also add a minimal [test project](docs/examples.md) and exercise it from a Rust integration test. A failing-language fixture is useful too: assert the intended diagnostic, not just a nonzero exit.

| If you're changing… | Look here first |
| --- | --- |
| Syntax | [Lexer](src/lexer/), [parser](src/parser/), [AST](src/ast/), [formatter](src/formatter/) and [editor grammar](vscode-extension/syntaxes/) |
| Type rules or imports | [Type checker](src/type_system/), [module loader](src/module_loader.rs) and [language notes](language-spec/) |
| Generated code or memory | [LLVM lowering](src/codegen/), [C runtime](runtime/) and [ownership contract](language-spec/requirements/memory-model.md) |
| A library function | [Registration](src/type_system/module_resolver/), [lowering](src/codegen/functions_stdlib.rs), [runtime](runtime/) and [reference](STDLIB.md) |
| A command | [CLI dispatch](src/app.rs), [CLI tests](src/app/) and [command guide](docs/cli.md) |
| User documentation | [Documentation index](docs/README.md) and the runnable source behind the example |

The [compiler map](docs/compiler.md) explains how the pieces connect. [Plans](plans/) track implementation work; [proposals](docs/design/) are not API guarantees.

## Choose checks for your change

Run commands from the repository root. **`cargo test` tests the compiler; `opal test` runs tests written in Opalescent.**

```bash
cargo fmt --check
cargo test
cargo test --features integration --test integration_e2e fs_markdown_roundtrip
opal test --root test-projects/native-testing-basic
```

For documentation changes, follow the links and run the example commands from the stated directory. Integration tests compile and execute real programs; use temporary directories and bounded subprocess helpers, not a developer-specific path. Keep fixture inputs and expected output under version control, not generated binaries or logs.

Run `bash scripts/check-line-count.sh` to check Rust file limits. The first run builds the debug compiler through Cargo and caches the repository's [cfc](test-projects/cfc/README.md) under `target/tools/`. No global installation or PATH change is needed. Subsequent runs rebuild the checker when its sources, manifest or compiler change. Edit [cfc.limits](cfc.limits) to change project policy without rebuilding. The launcher exits with the checker's status (0 for success, 1 for violations, 2 for a scan or configuration error); build failures also stop the check.

For broader checks, install `cargo-make` with `cargo install cargo-make`, and add Clippy and rustfmt with `rustup component add clippy rustfmt`. See [Makefile.toml](Makefile.toml) for individual tasks.

```bash
cargo make lint
cargo make test-all
cargo test --features integration
cargo make build
```

`cargo make test-all` serializes the default suite and the `integration_e2e` target. The separate `--features integration` command also enables the array, formatter, hot-reload and printing integration suites.

- **Runtime work:** install `cppcheck` and make sure `clang` is on PATH under that unversioned name. Run `cargo make c-quality` and, on Linux, `bash scripts/array_memory_sanitizer.sh` (GNU-compatible linker and Clang sanitizers or Valgrind). After a debug build, `bash scripts/perceus_benchmark.sh` compares allocation counts with and without reuse.
- **VS Code:** with Node.js and pnpm, run `(cd vscode-extension && pnpm install --frozen-lockfile && pnpm lint && pnpm test)`. The local pre-commit hook, when installed, also runs extension checks. Git hooks are not installed by cloning.
- **Cross-target work:** Linux 32-bit builds need multilib (`gcc-multilib g++-multilib` on Debian/Ubuntu). For Windows, follow [MSVC setup](docs/cli.md#windows-from-linux) with xwin 0.9.0 and Wine 8+. Run `cargo build --release`, then `bash scripts/verify-wine-prereqs.sh`. Look for `OK` rather than `SKIP` before running `cargo make wine-tests`.

## Sending a change

Keep commits focused. Explain the user-visible difference, link the regression test, update the affected guide and list checks run or skipped. For bugs, include a minimal program, exact command, expected and actual output, OS, Rust and LLVM versions and commit. Follow the [code of conduct](CODE_OF_CONDUCT.md) and [report security issues privately](SECURITY.md).
