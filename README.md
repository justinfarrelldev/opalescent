# Opalescent

Opalescent is an experimental, statically typed language for writing native programs. It uses indentation for blocks, checks errors at compile time, and compiles through LLVM. Here’s a [complete first program](test-projects/hello-world/src/main.op):

```opal
##
  Description: Greet the reader by name.
##
entry main = f(args: string[]): void =>
    let world = 'world'
    print('Hello {world}')
    return void
```

The `##` block documents the entry point. `let` gives a value a name. Inside a string, `{world}` inserts that value. Change `'world'` to your name and run the program again to see the difference.

## Requirements

Start with stable Rust (edition 2024), LLVM **14** development libraries and a C compiler/linker. On Debian or Ubuntu, see [setup instructions](CONTRIBUTING.md#setup) for the packages. You don't need the editor extension or the contributor test tools to run examples.

## Try it locally

From the repository root on Linux:

```bash
export LLVM_SYS_140_PREFIX=/usr/lib/llvm-14
cargo build --locked
./target/debug/opalescent run test-projects/hello-world/src/main.op
```

The compiler prints the binary path, then the program prints `Hello world`. If LLVM isn't found, check that `"$LLVM_SYS_140_PREFIX/bin/llvm-config" --version` reports 14.x.

For the shorter `opal` command used in the guides, set this alias in the same shell:

```bash
alias opal="$PWD/target/debug/opalescent"
opal check --project test-projects/hello-world
opal run test-projects/simple-quiz/src/main.op
```

The [quiz](test-projects/simple-quiz/src/main.op) asks for a name and a number. Try a word instead of a number to see how `guard` handles a parsing error.

## Try structured async

Run a [capacity-one channel](test-projects/async-channel/src/main.op) with `opal run test-projects/async-channel/src/main.op`. The producer publishes `Ada` and `Grace`. It must wait for the reader to make room before the second send. The reader drains the channel before joining the producer.

For larger examples, try these offline tests from the repository root:

```bash
opal test --root test-projects/weather-greeting
opal test --root test-projects/small-database-extended
opal test --root test-projects/async-isolated
```

The [weather greeting](test-projects/weather-greeting/README.md) animates a terminal while a forecast is pending. Its tests use scripted responses, not your location. The [database](test-projects/small-database-extended/README.md) shares one owner between TCP and HTTP clients. The [isolated call](test-projects/async-isolated/README.md) starts a supervised child process on Linux with glibc 2.34 or later. See [the async reference](STDLIB.md#local-deadlines-and-cancellation-standardasync) for cancellation and worker choices.

## Where next?

| I want to… | Start here |
| --- | --- |
| Learn the language | [Crash course](OPALESCENT_CRASH_COURSE.md) · [Runnable examples](docs/examples.md) |
| Build a project | [Command guide](docs/cli.md) · [Standard library](STDLIB.md) · [VS Code](vscode-extension/README.md) |
| Write my first test | [Native testing guide](docs/native-testing.md) |
| Work on the compiler | [Contributor guide](CONTRIBUTING.md) · [Compiler map](docs/compiler.md) |
| Find a reference | [Documentation index](docs/README.md) |

Opalescent is still changing. Expect rough edges, including memory bugs; use it for experiments rather than production workloads. The compiler was developed largely with LLMs. [Report security issues privately](SECURITY.md).

[Apache 2.0 license](LICENSE) · [Code of conduct](CODE_OF_CONDUCT.md)
