# Opalescent

Opalescent is an experimental, statically typed programming language with explicit error handling, algebraic data types, native-code compilation through LLVM, and a small standard library focused on practical command-line programs.

This compiler was generated largely with LLMs.

If you already know what you are doing:

```bash
export LLVM_SYS_140_PREFIX=/usr/lib/llvm-14
cargo build --release
./target/release/opalescent run test-projects/hello-world/src/main.op
```

If you are new to language projects or to Opalescent, start with [OPALESCENT_CRASH_COURSE.md](OPALESCENT_CRASH_COURSE.md). It explains the language from the ground up and points at working programs in `test-projects/`. For standard library functions, see [STDLIB.md](STDLIB.md).

## What the language looks like

### Simple quiz ([test-projects/simple-quiz](test-projects/simple-quiz/src/main.op))

An interactive program that asks for a name, generates a random number, and checks the user's guess. It demonstrates imports, string interpolation, the `loop => ... break` expression form, `guard` error handling, and `if/else`.

```
import take_input, string_to_int32 from standard
import random_int32 from math
import type StandardInputErrors from standard.errors

entry main = f(args: string[]): void errors StandardInputErrors =>
    print('What is your name?')
    let name = propagate take_input()
    let quiz_num = random_int32(1, 5)

    print('Hello, {name}! Guess a number between 1 and 5')

    # loop => ... break is an expression that returns a value when it breaks.
    # Multiple named return values are destructured on the left.
    let user_input, user_number =
        loop =>
            let s = propagate take_input()
            # guard handles errors inline; continue retries the loop on failure.
            guard string_to_int32(s) into n else e =>
                print('Error: {e}')
                continue
            break user_input: s, user_number: n

    print('{user_number}, huh? Let\'s see how close you are, {name}...')

    if user_number is quiz_num:
        print('Wow, you guessed correctly! Congratulations!')
        return void

    if user_number < quiz_num:
        print('Oh no, too low, you lose!')
    else:
        print('Too high, you lose!')

    return void
```

### Labeled multiple returns ([test-projects/multiple-returns-basic](test-projects/multiple-returns-basic/src/main.op))

`test-projects/multiple-returns-basic` is a runnable fixture that shows the tested multi-return surface: required labels in the function signature, exact-name destructuring, explicit `returned_label: local_name` renaming, and `return other_multi()` pass-through.

```
let pair = f(): first: int32, second: int32 =>
    return first: 11 as int32, second: 22 as int32

let forwarded_pair = f(): first: int32, second: int32 =>
    return pair()

let pass_through_total = f(): int32 =>
    let first, second = forwarded_pair()
    return first + second

entry main = f(args: string[]): void =>
    let first, second = forwarded_pair()
    let first: renamed_first, second: renamed_second = pair()
    print('EXACT={first},{second}')
    print('RENAMED={renamed_first},{renamed_second}')
    print('PASS_THROUGH={pass_through_total()}')
    return void
```

For fallible success destructuring with `propagate` and statement `guard`, see `test-projects/multiple-returns-fallible/src/main.op`.

### Game of Life, types and rules ([test-projects/game-of-life-full](test-projects/game-of-life-full/src/))

A multi-file project with separate modules for board state, rendering, patterns, configuration, and rules. The two excerpts below are just a slice — see [test-projects/game-of-life-full](test-projects/game-of-life-full/src/) for the full project. They demonstrate product types, cross-file imports, `public let`, nested `while` loops, and flat `int8[]` boards.

**`life.types.op`**

```
public type LifeConfig:
    width: int64
    height: int64
    frames_per_second: int32
```

**`rules.op`**

```
import alive_cell, dead_cell from ./config
import is_alive_at from ./board

public let count_live_neighbors = f(board: int8[], width: int64, height: int64, x: int64, y: int64): int64 =>
    let mutable count: int64 = 0
    let mutable dy: int64 = -1
    while dy <= 1:
        let mutable dx: int64 = -1
        while dx <= 1:
            if dx is not 0 or dy is not 0:
                if is_alive_at(board, width, height, x + dx, y + dy):
                    count = count + 1
            dx = dx + 1
        dy = dy + 1
    return count

public let next_cell_state = f(board: int8[], width: int64, height: int64, x: int64, y: int64): int8 =>
    let neighbors = count_live_neighbors(board, width, height, x, y)
    if is_alive_at(board, width, height, x, y):
        if neighbors is 2 or neighbors is 3:
            return alive_cell()
        return dead_cell()
    if neighbors is 3:
        return alive_cell()
    return dead_cell()

public let next_generation = f(board: int8[], width: int64, height: int64): int8[] =>
    let mutable next_board: int8[] = []
    let mutable y: int64 = 0
    while y < height:
        let mutable x: int64 = 0
        while x < width:
            next_board.push(next_cell_state(board, width, height, x, y))
            x = x + 1
        y = y + 1
    return next_board
```

## Testing Opalescent code

Opalescent has a built-in test runner. Write tests in `tests/**/*.test.op` using
`scenario` and `it should` to describe behavior and `expect` to assert typed
values. The runner compiles the tests to native code and runs each case in a
fresh process, in parallel by default. No Rust test harness is needed to run
Opalescent tests.

```bash
./target/release/opalescent test --root test-projects/native-testing-basic --list
./target/release/opalescent test --root test-projects/native-testing-basic
```

The [testing guide](docs/native-testing.md) covers test syntax, per-attempt
Worlds with `setup` and `cleanup`, named examples, hooks, typed doubles, and
CLI reports. It also links to the test-only `standard.testing` helpers for
workspaces, diagnostic attachments, and testing a real terminal application.

## Project status

Opalescent is early software. **Memory bugs and general instability are to be expected**. Many pieces work end-to-end, but the language and library are still changing. The checklist below separates features that are implemented from features that are only planned or proposed. This list is based on the parser, type checker, code generator, standard-library registration, and integration tests in this repository.

Opalescent is currently well-suited for simple projects, though complex use cases may hit rough edges. For concrete examples of what the language can do, see the [Game of Life](test-projects/game-of-life-full/), [simple-quiz](test-projects/simple-quiz/), and [strict guard propagation](test-projects/strict-guard-propagation/) test projects.

### Implemented and tested

- [x] `.op` source files and `.types.op` type-definition files
- [x] `entry main` program entry points
- [x] `let` bindings, `mutable` bindings, assignment, and explicit `return`
- [x] Functions declared with `f(...)` signatures
- [x] Labeled multiple returns with required signature labels, labeled return sites, exact-name destructuring, explicit `returned_label: local_name` renaming, return pass-through, cross-module label metadata, and the fixture-backed fallible `propagate` and statement `guard` success destructuring forms
- [x] Primitive types: `boolean`, `string`, `void`, signed/unsigned integer widths, and floating-point widths
- [x] Algebraic data types: product types, sum types, enums, and recursive types
- [x] Generic type syntax and selected generic surfaces such as `Weak<T>` and standard-library array helpers
- [x] String interpolation with single-quoted strings such as `'Hello {name}'`
- [x] Compiler-owned string value semantics for ordinary returns, parameters, product fields, variant payloads, field reads, and string arrays, so defensive copy helpers are not required for ownership safety
- [x] Strings with `.length` and zero-based Unicode scalar access through fallible `.at(...)` reads such as `message.at(0)` and `message.at(message.length - 1)`, returning `string` values with no public `char` type
- [x] Arrays with `.length`, fallible `.at(...)` reads, indexed assignment, `push`, `pop`, `map`, `filter`, `reduce`, `zip`, and related helpers
- [x] Algebraic data type parsing/type work and `is`-based ADT/value checks in fixtures
- [x] Block `with:` record update expressions for nominal product values
- [x] `if`, `while`, `for`, `while true`, `continue`, and the fixture-backed `loop => ... break name: value` expression form
- [x] Multiple return limitations documented and tested: labels are ordered metadata for callers, docs, diagnostics, and cross-module checks, not tuple storage, not function type identity, not ABI identity, and not a value-reordering mechanism
- [x] Fallible functions with `errors ...` clauses and named error sets
- [x] `propagate`, `guard ... else`, and `guard ... into ... else` error handling
- [x] Importing functions and types from other files
- [x] Standard-library I/O, string, bytes, filesystem, terminal, stdout-writer, time/frame-clock, and process symbols
- [x] Dedicated `Bytes` values with hex conversion, concatenation, slicing, and `.length`
- [x] Native compilation, `opal run`, `opal check`, `opal build`, `opal fmt`, `opal doc`, `opal test`, `opal bench`, `opal watch`, and `opal lsp --stdio`
- [x] [Compiled native tests](docs/native-testing.md) with scenarios, Worlds, named examples, typed assertions and doubles, and text/JSON/JUnit reports
- [x] Linux native builds and Windows MSVC target support through the documented cross-compilation path
- [x] VS Code syntax highlighting and LSP wiring under `vscode-extension/`

### Implemented but still experimental

- [x] Package-manager help topics exist, but `opal pkg` command execution currently reports `not yet implemented`.
- [x] Hot-reload components exist in the codebase, but public production guarantees are still being defined.
- [x] Windows/Wine validation exists in tests and scripts, but host setup is more involved than the Linux quick start.
- [x] The selected terminal session/input proposal (`typed-event-session`) has Rust runtime/stdlib model support plus generated-program lowering for session open/read/write/flush/close, size/capability queries, high-level session rendering, pause/resume, deterministic fake-backend events, diagnostic write/format declaration coverage, and the editor-relevant chord-router subset. Production generated fixtures do not yet construct structured `TerminalDiagnostic` objects. Historical terminal-input alternatives remain archived proposal records, not compatibility APIs. Windows process-control remains unsupported by contract.

### Planned or proposed, not finished

- [ ] Regex standard-library module (`stdlib-proposals/regex/`)
- [ ] Crypto hashing standard-library module (`stdlib-proposals/crypto-hashing/`)
- [ ] HTTP/network standard-library layer (`stdlib-proposals/network-http-layer/`)
- [ ] Subprocess execution API (`stdlib-proposals/subprocess-exec/`)
- [x] Terminal session/input API (`stdlib-proposals/terminal-session-input/`)
  - Selected v1 implementation work follows [`typed-event-session`](./stdlib-proposals/terminal-session-input/typed-event-session/proposal.md), with chord companion support from [`CHORDS.md`](./stdlib-proposals/terminal-session-input/CHORDS.md) and test-only fake backend support from [`TESTING.md`](./stdlib-proposals/terminal-session-input/TESTING.md). Historical alternatives remain non-v1 records; do not use packet-stream or batched-pump API names.
- [ ] JSON/TOML serialization APIs (`stdlib-proposals/serialization/`)
- [ ] Compression APIs (`stdlib-proposals/compression/`)
- [ ] UUID APIs (`stdlib-proposals/uuid/`)
- [ ] Snapshot- and property-testing DSLs
- [ ] Final memory-model design beyond the current reference-counted runtime (`memory-model-proposals/`)
- [ ] Final public package registry and publishing flow

## Repository layout

```text
src/                  Rust implementation of the compiler and tools
runtime/              C runtime used by generated programs
stdlib/               Documentation-oriented prelude signatures
tests/                Rust integration tests for the compiler
test-projects/        Small Opalescent projects used as examples and integration fixtures
language-spec/        Current language notes and sample programs
stdlib-proposals/     Draft standard-library design proposals
memory-model-proposals/ Draft memory-management design proposals
vscode-extension/     VS Code grammar and extension scaffolding
scripts/              Development and verification scripts
```

`test-projects/` is intentionally part of the public repo: each project is both a regression fixture and an example you can study.

## Requirements

- Rust toolchain with edition 2024 support.
- LLVM 14 development libraries. On Debian/Ubuntu this is usually `llvm-14` and related development packages.
- `LLVM_SYS_140_PREFIX` set to the LLVM 14 installation prefix.
- A C toolchain/linker for your host platform.

Linux example:

```bash
export LLVM_SYS_140_PREFIX=/usr/lib/llvm-14
cargo build --release
```

macOS example, assuming Homebrew LLVM 14:

```bash
export LLVM_SYS_140_PREFIX="$(brew --prefix llvm@14)"
cargo build --release
```

## Build and run

Build the compiler:

```bash
cargo build --release
```

The compiled binary is named `opalescent`. Most examples in the documentation use `opal` as the command name. It is recommended to set up an alias, see [CONTRIBUTING.md](CONTRIBUTING.md) for the suggested alias setup, though the examples below use `./target/release/opalescent` instead.

Run a single source file:

```bash
./target/release/opalescent run test-projects/hello-world/src/main.op
```

Type-check without generating a binary:

```bash
./target/release/opalescent check test-projects/hello-world/src/main.op
```

Build a project from a directory containing `opal.toml` and `src/main.op`:

```bash
cd test-projects/hello-world
../../target/release/opalescent build
```

Format a source file:

```bash
./target/release/opalescent fmt --check test-projects/hello-world/src/main.op
```

Generate Markdown docs from a source file:

```bash
./target/release/opalescent doc test-projects/hello-world/src/main.op
```

## Memory management

Opalescent uses single-threaded, non-atomic reference counting. Ordinary values own their data; `ref` and `mutable ref` borrow caller storage without copying it. The compiler can move a last use or recycle compatible, unobserved storage. It releases nested values iteratively and does not collect strong cycles: use `weak_ref` for back edges. See the [memory model](language-spec/requirements/memory-model.md) for lifetime, FFI and hot-reload rules.

On Linux, `bash scripts/array_memory_sanitizer.sh` checks loop stack usage in applications and native workers, then runs generated programs with allocation checks and unsuppressed leak detection. It requires LLVM, a GNU-compatible linker and Clang with sanitizer support or Valgrind.

After `cargo build`, run `bash scripts/perceus_benchmark.sh` to compare the same million-iteration array reconstruction with and without storage donation. The Linux harness reports array allocations, reuse, generated retain/release calls, peak logical RC bytes (not process RSS) and CPU time. It checks output and allocation counts, not machine-specific timing.

## String ownership and access

Ordinary `string` values are compiler-owned values. Returning a string literal, returning a string parameter, storing a string in a product field or variant payload, reading a string field, and storing strings in arrays are safe without a defensive copy helper. The compiler/runtime retain, transfer, or release managed string storage as needed; static string literals are not freed as heap allocations.

Public string access uses zero-based Unicode scalar positions through fallible `.at(...)` calls. `message.at(0)` returns a one-scalar `string` on success, and `message.at(message.length - 1)` returns the last scalar as another `string`. Opalescent does not expose a public `char` or `rune` type for this feature. New string helper functions such as `string_find_index_or`, `string_find_last_index_of_text`, `string_take_prefix`, `string_take_suffix`, and `string_extract_range` follow the same Unicode-scalar indexing model.

```opal
entry main = f(args: string[]): void =>
    let message = 'aéf'

    guard message.at(1) into unicode else err =>
        print('index error: {err}')
        return void

    print('unicode={unicode}')
    return void
```

Out-of-bounds `.at(...)` reads surface `IndexOutOfBoundsError`, so callers must use `guard` or `propagate`. When left unhandled, the runtime currently prints `IndexOutOfBoundsError` on stderr. Likewise, `string_join` is now allocation-fallible and must be handled with `guard` or `propagate`.

## CLI reference

| Command | Status | Purpose |
|---|---:|---|
| `opal <file.op>` | working | Compile one source file and print the generated binary path. |
| `opal <file.op> --run` | working | Compile and run one source file. |
| `opal run <file.op> [-- args...]` | working | Compile and run one source file, forwarding args after `--`. |
| `opal run` | working | Compile and run the current `opal.toml` project. |
| `opal check <file.op>` | working | Lex, parse, validate file role, and type-check. |
| `opal build` | working | Build the current `opal.toml` project. |
| `opal fmt [--check] [--config <path>] [--output <path>] <file>` / `opal fmt --project [path] [--check] [--config <path>]` | working, but not perfect | Format one Opalescent source file or every `.op` file in a project. Needs additional work done in the future. |
| `opal doc <file.op>` | working | Generate Markdown documentation from doc comments. |
| `opal test [options]` | working | Check, list, or run native Opalescent tests on the host. See [test options and reports](docs/native-testing.md#cli-scheduling-and-reports). |
| `opal bench` | stub | Runs two hard-coded micro-benchmarks (`parse` and `typecheck` on `"let x = 1"`); project-level benchmark discovery is not implemented. |
| `opal watch <file.op>` | working | Recompile and run when a source file changes. |
| `opal lsp --stdio` | stub | Creates the LSP server instance and prints a startup message, but no stdio message loop is wired up; the server cannot respond to editor requests. |
| `opal pkg <command>` | planned | Help exists; command execution is not implemented yet. |

## Windows targets

Opalescent can target Windows MSVC from Linux when the Windows SDK is available through `xwin` and `clang-cl`/`lld-link` are configured. The short version is:

```bash
cargo install xwin --locked
xwin --accept-license splat --output ~/.xwin
export LLVM_SYS_140_PREFIX=/usr/lib/llvm-14
export XWIN_CACHE=$HOME/.xwin
export OPAL_XWIN_SYSROOT=$HOME/.xwin
export OPAL_MSVC_CC=$LLVM_SYS_140_PREFIX/bin/clang-cl
```

Then build an Opalescent project with:

```bash
opal build --target x86_64-pc-windows-msvc
```

Use the scripts and Windows integration tests as the source of truth when changing this area. For text-processing APIs, document `\n`, `\r\n`, and bare `\r` behavior explicitly rather than assuming platform newline normalization.

## Documentation

Top-level Markdown files are intended to answer different questions:

| File | What it is for |
|---|---|
| [README.md](README.md) | Project overview, status, requirements, build/run commands, and the feature checklist. |
| [OPALESCENT_CRASH_COURSE.md](OPALESCENT_CRASH_COURSE.md) | Beginner-friendly language tutorial, local `opal` alias setup, and common language footguns. |
| [STDLIB.md](STDLIB.md) | User-facing standard-library reference with function behavior, signatures, and error notes. Includes notes on the `exit_process` `void` now / `never` later footgun. |
| [Testing guide](docs/native-testing.md) | Write and run Opalescent tests; reference for test syntax, Worlds, assertions, doubles, and runner options. |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Contributor setup, architecture map, testing strategy, documentation rules, and PR checklist. |
| [ARRAY_FEATURES.md](ARRAY_FEATURES.md) | Notes on implemented array behavior and array-related language/runtime support. |
| [ERROR_HANDLING_STANDARDS.md](ERROR_HANDLING_STANDARDS.md) | Error-handling design expectations and implementation standards. |
| [HOT_RELOAD_ARCHITECTURE.md](HOT_RELOAD_ARCHITECTURE.md) | Hot-reload subsystem architecture and design notes. |
| [REFACTORING_GUIDE.md](REFACTORING_GUIDE.md) | Guidance for safe refactors in the compiler codebase. |
| [SECURITY.md](SECURITY.md) | How to report security-sensitive issues. |
| [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) | Community behavior expectations and enforcement. |
| [GAME_OF_LIFE_POST_MORTEM.md](GAME_OF_LIFE_POST_MORTEM.md) | Historical Game of Life debugging notes, if retained in the branch. |

Design proposal directories such as `stdlib-proposals/`, `memory-model-proposals/`, `error-handler-proposals/`, and `game-of-life-proposals/` contain draft options. They are useful context, but they are not finished API guarantees.

## Contributing

Contributions are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening issues or pull requests.

## License

This repository uses Apache 2.0. See LICENSE.
