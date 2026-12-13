# Opalescent Language Support

VS Code support for Opalescent source files (`.op`), type definitions (`.types.op`), and native tests (`.test.op`).

## Features

- TextMate syntax highlighting for current Opalescent syntax.
- Compiler-backed diagnostics through `opalescent check --json`.
- Formatting through `opalescent fmt`.
- Command palette actions for lint/check, format, build, run, and selecting the compiler binary.
- Code lenses above `entry` declarations for build and run.
- Project-wide symbol, keyword, snippet, primitive type, and standard-library completions with auto-import edits for public/importable declarations.
- Conservative text-indexed go-to-definition and find-implementation support.

## Native tests

Open `tests/**/*.test.op` for scenario, World, hook, example, assertion and double snippets. Test modules also get `standard.testing` completions and imports, fixture navigation, and callback-local symbols. Projects without `opal.toml` use the parent of `tests/` as the test root.

**Run Tests** runs the suite. **Run Matching Tests** uses the case title as an `opal test --filter` substring, so it includes named examples and may match more than one case. Run Project from a test module also runs the suite.

Automatic checks use `opal test --list --reporter json` on saved sources, without executing callbacks. Runner errors without a source span appear on the first line. The production formatter cannot parse test declarations, so the extension leaves native test files unchanged.

## Compiler binary

Set `opalescent.binaryPath` to the compiler binary, or run `Opalescent: Select Compiler Binary` from the command palette. If unset, the extension tries common workspace build outputs and PATH names.

## Commands

- `Opalescent: Select Compiler Binary`
- `Opalescent: Lint Current File`
- `Opalescent: Format Document`
- `Opalescent: Build Project`
- `Opalescent: Run Project`
- `Opalescent: Run Tests`

## Settings

- `opalescent.binaryPath`
- `opalescent.lintOnSave`
- `opalescent.lintOnChange`
