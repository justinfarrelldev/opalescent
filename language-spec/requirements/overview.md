# Source conventions

Opalescent is statically typed and compiled to native code through LLVM. See [the compiler map](../../docs/compiler.md) for the build stages and [the crash course](../../OPALESCENT_CRASH_COURSE.md) for a tutorial.

- Use `snake_case` for module filenames, functions and variables; use `PascalCase` for named types. Keep [types and executable declarations in separate files](modules.md).
- Indentation groups statements. Use `=>` for a function body and `:` for an `if` or `while` block. Keep indentation consistent and review `opal fmt` output.
- Write `return` explicitly, including `return void` for a function with no result. Label multiple results in the signature and at the return site.
- Declare possible failures with `errors`. Use `guard` for local handling or `propagate` to pass an error to the caller.
- Use `as` for a statically safe [numeric conversion](math.md). For fallible conversions use [standard.numeric](../../STDLIB.md#checked-numeric-conversions).

## Text

Strings use single quotes and interpolate `{expression}`. `.length` counts Unicode scalar values, not UTF-8 bytes or terminal cells. `.at(index)` returns a one-scalar `string`, not a `char`. The index must satisfy `0 <= index < value.length`; handle `IndexOutOfBoundsError` with `guard` or `propagate`.

`string_is_blank` and `string_trim_whitespace` use Unicode `White_Space`. `string_split_lines` accepts `\n`, `\r\n` and bare `\r`. These rules describe string data, not source indentation. See [string helpers](../../STDLIB.md#strings) and [string ownership](memory-model.md).
