# Opalescent documentation

## Writing a program

1. [Install and run the compiler](../README.md#try-it-locally). The [command guide](cli.md) explains standalone files, projects and cross-compilation.
2. Work through the [crash course](../OPALESCENT_CRASH_COURSE.md) or start with a [runnable example](examples.md).
3. Look up [arrays](arrays.md), [library functions and errors](../STDLIB.md) or [VS Code support](../vscode-extension/README.md).

## Testing a program

Start with [writing and running tests](native-testing.md). For more detail see [values and assertions](native-testing-values.md), [temporary workspaces](native-testing-workspaces.md), [terminal programs](native-testing-terminal.md), [reports and attachments](native-testing-reports.md) and [compiled artifacts](native-testing-artifacts.md).

## Changing the compiler

- [Contributing](../CONTRIBUTING.md): setup, a first change and verification.
- [Compiler map](compiler.md): from source text to a linked executable.
- [Language notes](../language-spec/requirements/), [array specification](../language-spec/ARRAY_FEATURES.md) and [memory model](../language-spec/requirements/memory-model.md): file roles, types, ownership, ABI and runtime constraints.

[Design proposals](design/README.md), [plans](../plans/) and [project retrospectives](history/README.md) explain decisions and experiments. They may use syntax that was changed or never implemented. Check current examples and tests before relying on a feature.
