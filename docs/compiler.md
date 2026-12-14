# Compiler map

Opalescent is implemented mostly in Rust, with a C runtime linked into generated programs.

| Area | Main files | What lives there |
|---|---|---|
| CLI | `src/main.rs`, `src/app.rs` | Command-line dispatch for `run`, `check`, `build`, `fmt`, `doc`, `test`, `bench`, `watch`, `lsp`, and package-manager help. |
| Lexer/parser/AST | `src/lexer/`, `src/parser/`, `src/ast/`, `src/token.rs` | Source text, tokens, parse tree, declarations, imports, expressions, and statements. |
| Type system | `src/type_system.rs`, `src/type_system/` | Type checking, module interfaces, generic solving, ADT validation, imports, purity checks, and error handling rules. |
| Codegen | `src/codegen.rs`, `src/codegen/` | LLVM lowering, runtime calls, array lowering, error ABI lowering, monomorphization, and cleanup logic. |
| Runtime | `runtime/*.c`, `runtime/*.h`, `src/runtime/` | C helpers linked into generated binaries and Rust-side runtime tests/helpers. |
| Standard library surface | [Standard library](../STDLIB.md), `src/type_system/module_resolver/`, `src/codegen/functions_stdlib.rs`, `runtime/` | User-visible symbols, type registration, codegen declarations, and runtime implementations. |
| Build system | `src/build_system/`, `Makefile.toml`, `scripts/` | Native linking, target triples, package/build config, cache helpers, and cross-platform scripts. |
| Tooling | `src/formatter/`, `src/doc_gen/`, `src/lsp/`, `vscode-extension/` | Formatter, documentation generation, language server, and editor integration. |
| Tests and fixtures | `src/**/tests.rs`, `tests/`, `test-projects/` | Rust unit tests, integration/e2e tests, and Opalescent programs used as examples and regression fixtures. |
| Design notes | [Language notes](../language-spec/), [design records](design/) | Current requirements and proposal material. Proposal directories are not finished API promises. |

## How the compiler pieces interface

The architecture table above tells you where code lives. This section explains how the pieces actually call each other during a normal compile/run.

### Compile pipeline diagram

```text
opal CLI
  |
  v
src/app.rs
  |  parses command-line intent: run/check/build/fmt/doc/test/bench/watch/lsp
  v
src/compiler.rs or tool-specific module
  |
  |-- run/check/build path -----------------------------------------------.
  |                                                                       |
  v                                                                       |
module_loader                                                             |
  |  resolves imports, validates .op vs .types.op file roles              |
  v                                                                       |
lexer -> parser -> AST                                                    |
  |      |        |                                                       |
  |      |        `-- src/ast/ defines declarations, expressions, types    |
  |      `----------- src/parser/ turns tokens into Program                |
  `------------------ src/lexer/ turns source into tokens                 |
  v                                                                       |
type_system                                                               |
  |  builds module interfaces, registers standard symbols, checks types    |
  |  and validates error propagation                                      |
  v                                                                       |
codegen                                                                   |
  |  lowers checked AST to LLVM IR, declares stdlib/runtime symbols,       |
  |  emits cleanup and error-ABI paths                                    |
  v                                                                       |
build_system + runtime                                                    |
  |  writes object files, materializes embedded C runtime, invokes linker  |
  v                                                                       |
native executable <-------------------------------------------------------'
```

### Module responsibilities and hand-offs

- `src/app.rs` is the CLI dispatcher. `run_with_args` decides whether to call `compile_program`, `compile_project`, `run_check_command`, `run_fmt_command`, `run_doc_command`, `run_test_command`, `run_bench_command`, `run_watch_command`, or the LSP path.
- `src/compiler.rs` owns the source-to-native pipeline. `compile_program` handles single-file builds; `compile_project` handles `opal.toml` projects; both delegate to run-policy variants so tests can use bounded subprocess timeouts.
- `compile_to_module_for_target` is the single-file front-end path: it normalizes tabs, calls `Lexer::new(...).tokenize()`, calls `Parser::new(...).parse()`, validates the file role, calls `TypeChecker::type_check_program`, creates `CodegenContext::for_triple`, and lowers declarations.
- `compile_project_with_run_policy` is the multi-file path: it reads `opal.toml`, asks `ModuleLoader::discover_all_modules` for dependency order, parses each module with `parse_source_to_program`, validates entries with `validate_entry_declarations_for_module`, registers module interfaces, codegens non-`.types.op` modules, emits one object per module, and links them.
- `src/module_loader.rs` resolves imports and enforces file-role rules. `resolve_import_path` handles local imports and the `standard` sentinel; `validate_module_file_role` is why `.types.op` files are treated differently from ordinary `.op` files.
- `src/lexer/` produces tokens and lexical diagnostics. It should not know about type rules or runtime behavior.
- `src/parser/` consumes tokens and builds `ast::Program`. It should validate syntax shape, not semantic correctness.
- `src/ast/` defines the shared data structures passed from parser to type checker and codegen.
- `src/type_system/` validates semantics. `TypeChecker` registers standard module symbols, resolves module interfaces, checks ADTs/generics/purity/errors, and rejects invalid programs before codegen.
- `src/type_system/module_resolver.rs` carries cross-module interfaces: exported symbols, private symbols, ADT fields, and standard-module symbols that imports can see.
- `src/codegen/` assumes the program has been type-checked. It lowers AST nodes to LLVM IR, manages runtime calls, handles arrays/strings/ADTs, emits cleanup logic, and uses monomorphization helpers for generic functions.
- `src/codegen/functions.rs` lowers function and import declarations. `src/codegen/functions_stdlib.rs` bridges language-level standard symbols to runtime function declarations. If you add a stdlib function, this file is usually involved.
- `emit_object_file` writes LLVM modules to `.o`/`.obj` files through Inkwell's target machine.
- `runtime/*.c` implements helpers used by generated programs: printing, parsing, bytes, strings, filesystem operations, reference counting, errors, and terminal/time helpers. `RuntimeTempFile` materializes the embedded runtime for native linking.
- `src/runtime/terminal/` owns the selected `typed-event-session` runtime model, lifecycle, platform backend contracts, fake test backend, output trust boundary, and chord router. Keep historical terminal alternatives out of this surface unless the proposal process explicitly selects a new version. Windows process-control remains an unsupported-host contract, not a terminal event.
- `src/build_system/targets.rs` describes target triples and file naming; `src/build_system/linker.rs` chooses and configures platform linkers. `link_object_files_with_policy` ties those pieces to the emitted object files.
- `src/formatter/`, `src/doc_gen/`, and `src/lsp/` reuse lexer/parser/type information without building binaries. `src/testing/native/` checks Opalescent suites and drives native worker compilation and execution.

### Standard-library hand-off

Trace a user-visible standard-library function from its documented signature to its implementation:

```text
STDLIB.md user-facing signature
  -> src/type_system/module_resolver/ signature registration
  -> src/codegen/functions_stdlib.rs runtime declaration/import resolution
  -> runtime/*.c or codegen lowering implementation
```

If any layer is missing, users may see confusing behavior: an import may type-check but fail at codegen, or a runtime helper may exist but be impossible to import. Keep these layers in sync.

### Tooling paths that do not produce a binary

```text
opal check: source -> lexer -> parser -> module role validation -> type_system
opal fmt:   source -> formatter parser/printer path -> formatted source
opal doc:   source -> lexer -> parser -> doc_gen Markdown renderer
opal lsp --stdio: constructs the server and exits; no request loop yet
```

These commands share pieces with compilation, but they intentionally stop before codegen or linking. `opal test --list` also checks without building; `opal test` without `--list` compiles and runs native workers.
