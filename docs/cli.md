# Using the compiler

`opal` below is a [shell alias](../README.md#try-it-locally) for `opalescent`. Start in the repository root. For help with an individual command, try `opal help check`.

## One file or a project?

```bash
opal check test-projects/hello-world/src/main.op
opal run test-projects/hello-world/src/main.op
```

Use a project when importing local modules. A minimal project has [opal.toml](../test-projects/hello-world/opal.toml) beside `src/`, with a single `entry main` in `src/main.op`. Copy those two inputs to start your own project. Don't copy `target/`.

```bash
opal check --project test-projects/multiple-returns-cross-module
(
    cd test-projects/multiple-returns-cross-module
    opal build
    opal run
)
```

`build` prints the executable path. `run` builds **and executes** it in the current directory. This matters for programs that read relative paths.

## Commands

| Command | Behavior |
| --- | --- |
| `opal file.op` | Compile a standalone source file. Add `--run` to execute it. |
| `opal run file.op -- arg1 arg2` | Compile, then pass the arguments after `--` to the program. |
| `opal check [--json] file.op` | Check one file without generating native code. |
| `opal check [--json] --project [directory]` | Check modules reachable from `src/main.op`; defaults to the current directory. |
| `opal build` / `opal run` | Use the current directory's `opal.toml` project. |
| `opal fmt file.op` | Format a source file. Use `--output path` for separate output or `--check` to detect changes without writing. |
| `opal fmt --project [directory]` | Format project sources. Both modes accept `--config path` and `--check`. Review the diff; the production formatter doesn't support native test declarations. |
| `opal doc file.op` | Print Markdown generated from source comments. A file is required; HTML output isn't implemented. |
| `opal test --root directory` | Run [native tests](native-testing.md). Add `--list` to check and list cases without executing them. |
| `opal watch file.op` | Poll one source file and recompile and run after changes. Stop with Ctrl+C. This isn't state-preserving hot reload. |

`opal bench` currently runs two built-in compiler microbenchmarks, not project benchmarks. `opal pkg` has help but no package operations. `opal lsp --stdio` initializes the server without serving editor requests. The [VS Code extension](../vscode-extension/README.md) invokes the compiler directly.

## Windows from Linux

Cross-compilation is experimental. In addition to LLVM 14, install `clang-cl` and `lld-link` and review the Windows SDK license before accepting it with `xwin`:

```bash
cargo install xwin --version 0.9.0 --locked
xwin --accept-license splat --output "$HOME/.xwin"
export XWIN_CACHE="$HOME/.xwin"
export OPAL_XWIN_SYSROOT="$XWIN_CACHE"
export OPAL_MSVC_CC="$LLVM_SYS_140_PREFIX/bin/clang-cl"
(cd test-projects/hello-world && opal build --target x86_64-pc-windows-msvc)
```

See the [link probe](../scripts/msvc_link_probe.sh) and [Wine prerequisites](../scripts/verify-wine-prereqs.sh) for troubleshooting. Building a Windows binary and running it under Wine are separate steps. Wine tests need Wine 8 or later and a host compiler built with `cargo build --release`.
