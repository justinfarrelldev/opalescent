# Opalescent Standard Library

Most functions come from `standard`. Use `standard.errors` for [error sets](#named-error-sets), `standard.numeric` for [checked conversions](#checked-numeric-conversions), `math` for [random integers](#random-integer-helpers), and `process` for [environment and path queries](#process-module). See also [terminal sessions](#terminal-sessioninput-apis) and [native test helpers](#native-testing-helpers-test-artifacts-only).

## Compatibility notes

- The `opal_std_` function prefix is reserved for native standard-library helpers. Import helpers by their documented names, not their native symbols.
- `Bytes`, paths, directory listings, metadata, string builders, frame clocks and stdout handles have compiler-managed lifetimes, including when stored in containers. Releasing a stdout handle does not close process stdout. Finishing a builder returns an independent string; unfinished builders also release their buffers. If push or finish reports `AllocationFailureError`, retrying is safe. An unrelated error set (for example, malformed hex) does not make allocation failure recoverable.
- Managed ownership is local to one execution domain. Worker queues transfer owned packets, not live managed pointers. Break strong cycles explicitly with `weak_ref`. Expired observers cannot resurrect children; the backing allocation remains reserved until the final observer is gone. See the [ABI and ownership contract](language-spec/requirements/memory-model.md) before exchanging values with C.
- Ordinary `string` values are compiler-owned: returning, storing, reading fields, and using string arrays should not require defensive copy helpers for ownership safety.
- Public string indexing and range-style string helpers use zero-based Unicode scalar positions, not byte offsets.
- `string_is_blank` and `string_trim_whitespace` use the Unicode `White_Space` property for the Unicode version bundled with this Opalescent release.
- `string_split_lines` recognizes `\n`, `\r\n`, and bare `\r` as line terminators and does not create an extra trailing empty line for a final terminator.
- `string_join` is allocation-fallible and must be handled with `propagate` or `guard`.

The authoritative implementation is split across:

- `src/type_system/module_resolver/` for language-level signatures and error types.
- `src/codegen/functions_stdlib.rs` for runtime symbol declarations and import resolution.
- `runtime/*.c` for many generated-program runtime helpers.
- [The numeric conversion table](src/numeric_conversions.rs) for supported source/destination pairs.

Names ending in `_sync` are blocking operations. If a signature has `errors ...`, call it with `propagate` or `guard`.

```opal
import path_from, read_text_sync from standard
import type FilesystemTextReadErrors from standard.errors

##
  Description: Read and display the local README file.
##
entry main = f(args: string[]): void errors FilesystemTextReadErrors =>
    let path = path_from('README.md')
    let text = propagate read_text_sync(path)
    print(text)
    return void
```

## Named error sets

`standard.errors` exports compile-time named error sets for common standard-library failure groups. Import them with `import type ... from standard.errors` and use them in `errors` clauses. They are aliases only: `propagate` and `guard` still check the expanded leaf errors.

Examples include `ParseErrors`, `NumericConversionErrors`, `BytesErrors`, `StringSliceErrors`, `StdoutWriterErrors`, `RenderErrors`, `TimeErrors`, `FilesystemReadErrors`, `FilesystemWriteErrors`, `ProcessPathErrors`, and `ConsoleIoErrors`. Singular legacy aliases such as `BytesError`, `OutputError`, and `FilesystemReadError` remain accepted for compatibility, but new code should prefer plural `*Errors` names.

```opal
import print_text_sync, flush_standard_output_sync from standard
import type StdoutWriterErrors from standard.errors

let write_status = f(text: string): void errors StdoutWriterErrors =>
    propagate print_text_sync(text)
    propagate flush_standard_output_sync()
    return void
```

## Console I/O

```opal
import print, println, take_input from standard
```

### `print(value): void`

Prints a displayable value. The surface is generic: strings, booleans, integers, floats, and other supported display values are lowered to the appropriate runtime printing path.

```opal
print('hello')
print(42)
print(true)
```

### `println(text: string): void`

Prints one string line. This is registered as a standard symbol for string-only line output.

```opal
println('hello')
```

### `take_input(): string errors StandardInputReadError`

Reads one line from standard input and returns it without the trailing newline. Callers must handle `StandardInputReadError` with `guard` or `propagate`. Empty input at EOF fails with `StandardInputReadError: EndOfInput`; a final line without a newline is still returned successfully.

```opal
let answer = propagate take_input()
print('you typed {answer}')
```

## Parsing strings into numbers

```opal
import string_to_int8, string_to_int16, string_to_int32, string_to_int64,
    string_to_uint8, string_to_uint16, string_to_uint32, string_to_uint64,
    string_to_float32, string_to_float64
from standard
```

These parse decimal text into the requested numeric type. They skip leading Unicode `White_Space`, require the whole trimmed input to be valid, and fail with `ParseError` for invalid digits, empty input, or values outside the target range.

| Function | What it returns | Description |
|---|---|---|
| `string_to_int8(text: string): int8 errors ParseError` | `int8` | Parses a signed 8-bit integer. |
| `string_to_int16(text: string): int16 errors ParseError` | `int16` | Parses a signed 16-bit integer. |
| `string_to_int32(text: string): int32 errors ParseError` | `int32` | Parses a signed 32-bit integer. |
| `string_to_int64(text: string): int64 errors ParseError` | `int64` | Parses a signed 64-bit integer. |
| `string_to_uint8(text: string): uint8 errors ParseError` | `uint8` | Parses an unsigned 8-bit integer. |
| `string_to_uint16(text: string): uint16 errors ParseError` | `uint16` | Parses an unsigned 16-bit integer. |
| `string_to_uint32(text: string): uint32 errors ParseError` | `uint32` | Parses an unsigned 32-bit integer. |
| `string_to_uint64(text: string): uint64 errors ParseError` | `uint64` | Parses an unsigned 64-bit integer. |
| `string_to_float32(text: string): float32 errors ParseError` | `float32` | Parses a 32-bit floating-point value. |
| `string_to_float64(text: string): float64 errors ParseError` | `float64` | Parses a 64-bit floating-point value. |

```opal
let n = propagate string_to_int32('123')
```

## Checked numeric conversions

```opal
import int64_to_int32, int32_to_uint16, float64_to_int32 from standard.numeric
```

Plain `A_to_B` numeric conversion helpers are checked, value-preserving conversions. They return the destination type on success and fail with `IntegerRangeError` when the value cannot be represented exactly by the destination type. There is intentionally no unchecked public variant and no saturating/wrapping/fallback variant in this surface.

Examples:

```opal
let row = propagate int64_to_int32(visible_rows + 1)
let port = propagate int32_to_uint16(configured_port)
let count = propagate float64_to_int32(42.0)
```

Other examples include `int32_to_int16` and `float64_to_float32`. Use these helpers when runtime narrowing or signedness/float conversion could fail. Statically safe widening casts can still use `as`.

## Converting values to strings

```opal
import int8_to_string, int16_to_string, int32_to_string, int64_to_string,
    uint8_to_string, uint16_to_string, uint32_to_string, uint64_to_string,
    float32_to_string, float64_to_string, bool_to_string
from standard
```

These allocate and return a decimal or boolean string representation of the input value. They do not declare errors.

| Function | Description |
|---|---|
| `int8_to_string(value: int8): string` | Converts a signed 8-bit integer to decimal text. |
| `int16_to_string(value: int16): string` | Converts a signed 16-bit integer to decimal text. |
| `int32_to_string(value: int32): string` | Converts a signed 32-bit integer to decimal text. |
| `int64_to_string(value: int64): string` | Converts a signed 64-bit integer to decimal text. |
| `uint8_to_string(value: uint8): string` | Converts an unsigned 8-bit integer to decimal text. |
| `uint16_to_string(value: uint16): string` | Converts an unsigned 16-bit integer to decimal text. |
| `uint32_to_string(value: uint32): string` | Converts an unsigned 32-bit integer to decimal text. |
| `uint64_to_string(value: uint64): string` | Converts an unsigned 64-bit integer to decimal text. |
| `float32_to_string(value: float32): string` | Converts a 32-bit float to compact decimal text. |
| `float64_to_string(value: float64): string` | Converts a 64-bit float to compact decimal text. |
| `bool_to_string(value: boolean): string` | Returns `true` or `false`. |

Example from the filesystem roundtrip fixture:

```opal
print('roundtrip: ok ({int64_to_string(actual.length)} bytes match)')
```

## Strings

```opal
import string_length, string_find_index_or, string_find_last_index_of_text,
    string_split_lines, string_is_blank, string_trim_whitespace,
    string_take_prefix, string_take_suffix, string_extract_range,
    string_insert_at, string_delete_range, string_replace_range,
    terminal_text_cell_width, terminal_text_clip_to_cells,
    string_join, string_builder_new, string_builder_push,
    string_builder_finish
from standard
```

### `string_length(text: string): int64`

Returns the number of Unicode scalar values in `text`. Source code usually uses the `.length` member syntax, which lowers to this helper.

```opal
let text = 'hello'
print('length: {text.length}')
```

### `string_find_index_or(text: string, search_text: string, fallback_index: int64): int64`

Returns the first Unicode scalar index where `search_text` appears in `text`.

- If `search_text` is empty, returns `fallback_index`.
- If `search_text` does not appear, returns `fallback_index`.

```opal
let index = string_find_index_or('hé🙂z', '🙂', -1 as int64)
```

### `string_find_last_index_of_text(text: string, search_text: string): int64 errors StringEmptySearchTextError, StringPatternNotFoundError`

Returns the last Unicode scalar index where `search_text` appears in `text`.

- `StringEmptySearchTextError` — `search_text` is empty.
- `StringPatternNotFoundError` — `search_text` does not appear in `text`.

```opal
let last = propagate string_find_last_index_of_text('bananana', 'ana')
```

### Literal searches and ASCII checks

Import these pure functions from `standard`. None allocates a result or declares errors. Comparisons are literal, without Unicode normalization or locale rules. Use `Bytes` for data containing embedded zero bytes.

| Signature | Rule and example |
|---|---|
| `string_starts_with(text: string, prefix: string): boolean` | Match only at the beginning. `string_starts_with('test_a.rs', 'test_')` is true. An empty prefix always matches. |
| `string_ends_with(text: string, suffix: string): boolean` | Match only at the end. `string_ends_with('é.rs', '.rs')` is true. Empty suffixes match, longer suffixes do not. |
| `string_contains(text: string, search_text: string): boolean` | Look anywhere for a nonempty pattern. `string_contains('a🙂b', '🙂')` is true; an empty search returns false. |
| `string_count(text: string, search_text: string): int64` | Count non-overlapping occurrences from the left. `string_count('aaa', 'aa')` is 1. Empty or absent patterns give 0. |
| `string_find_last_index_or(text: string, search_text: string, fallback_index: int64): int64` | Last starting scalar index, allowing overlaps. `string_find_last_index_or('🙂aaa', 'aa', -1)` is 2. Empty or absent patterns return the fallback unchanged. |
| `string_is_ascii(text: string): boolean` | Every scalar is ASCII, including controls. `string_is_ascii('')` is true; `string_is_ascii('é')` is false. |
| `string_is_unicode_letter(text: string): boolean` | Exactly one Unicode 14.0 letter (general category L), independent of locale. `東` and `é` pass; `２`, `☃` and `ab` fail. |
| `string_is_ascii_letter(text: string): boolean` | Exactly one A–Z or a–z. `string_is_ascii_letter('Z')` is true; `'ab'` and `'é'` fail. |
| `string_is_ascii_digit(text: string): boolean` | Exactly one 0–9. `string_is_ascii_digit('0')` is true; `'10'` fails. |
| `string_is_ascii_digits(text: string): boolean` | One or more 0–9. `string_is_ascii_digits('007')` is true; empty text, signs and spaces fail. Does not check numeric range. |
| `string_equals_ignoring_ascii_case(left: string, right: string): boolean` | Ignore only ASCII letter case. `string_equals_ignoring_ascii_case('Aé', 'aé')` is true, but `'Aé'` and `'aÉ'` differ. |

See [the runnable queries](test-projects/string-queries/src/main.op) and [CFC’s filename filter](test-projects/cfc/src/check.op).

### Transforming and splitting text

Import these from `standard`. Each result is independently owned, including unchanged text and empty fields. All ten operations can report `AllocationFailureError`, including when output cannot fit. Use `guard` or `propagate` as in [the transformation fixture](test-projects/string-transformations/src/main.op).

**Empty values:** stripping, splitting with these two functions, replacing and repeating require nonempty source text. `StringEmptyInputError` is a separate leaf, not part of `StringSearchErrors` or `StringProcessingErrors`. It takes precedence over an empty pattern or negative count; validation precedes allocation. Trimming and case changes accept `''`. An empty *result* is always valid.

| Signature | Behavior after `propagate` |
|---|---|
| `string_strip_prefix(text: string, prefix: string): string errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Remove one nonempty prefix if present. `string_strip_prefix('++a', '+')` → `'+a'`. A miss keeps all text. |
| `string_strip_suffix(text: string, suffix: string): string errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Remove one nonempty suffix if present. `string_strip_suffix('.rs', '.rs')` → `''`. A miss keeps all text. |
| `string_trim_leading_whitespace(text: string): string errors AllocationFailureError` | Remove initial Unicode `White_Space` only. `string_trim_leading_whitespace(' a ')` → `'a '`. |
| `string_trim_trailing_whitespace(text: string): string errors AllocationFailureError` | Remove final Unicode `White_Space` only. `string_trim_trailing_whitespace(' a ')` → `' a'`. |
| `string_to_ascii_lowercase(text: string): string errors AllocationFailureError` | Convert A–Z only. `string_to_ascii_lowercase('ÉX')` → `'Éx'`. |
| `string_to_ascii_uppercase(text: string): string errors AllocationFailureError` | Convert a–z only. `string_to_ascii_uppercase('éx')` → `'éX'`. |
| `string_split(text: string, separator: string): string[] errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Split left to right at non-overlapping literal separators. `string_split(',a,,', ',')` → `['', 'a', '', '']`. A miss returns `[text]`. Empty separator fails. |
| `string_split_whitespace(text: string): string[] errors StringEmptyInputError, AllocationFailureError` | Return nonempty words between Unicode whitespace runs. `string_split_whitespace('  a  b ')` → `['a', 'b']`; whitespace alone gives `[]`, but `''` fails. |
| `string_replace_all(text: string, search_text: string, replacement: string): string errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Replace a nonempty literal left to right without overlap or rescanning replacements. `string_replace_all('12-34', '-', '')` → `'1234'`. |
| `string_repeat(text: string, count: int64): string errors StringEmptyInputError, StringNegativeCountError, AllocationFailureError` | Concatenate copies. `string_repeat('ab', 2)` → `'abab'`. Zero copies yield `''`, negative counts fail. `string_repeat('', 0)` fails because the source is empty. |

### `string_split_lines(text: string): string[] errors AllocationFailureError`

Splits `text` into logical lines.

- Recognized line terminators: `\n`, `\r\n`, and `\r`
- Line terminators are not included in the returned strings
- A final trailing terminator does not create an extra empty string

```opal
let lines = propagate string_split_lines('a\n\nb')
# ['a', '', 'b']
```

### `string_is_blank(text: string): boolean`

Returns `true` when `text` is empty or every Unicode scalar value in `text` has the Unicode `White_Space` property for this Opalescent release.

### `string_trim_whitespace(text: string): string errors AllocationFailureError`

Removes leading and trailing Unicode `White_Space` scalar values. Interior whitespace is preserved.

### `string_take_prefix(text: string, count: int64): string errors StringNegativeCountError, StringRangeOutOfBoundsError, AllocationFailureError`

Returns the first `count` Unicode scalar values from `text`.

- `count == 0` returns `''`
- `count == text.length` returns the full string
- `StringNegativeCountError` — `count < 0`
- `StringRangeOutOfBoundsError` — `count > text.length`

### `string_take_suffix(text: string, count: int64): string errors StringNegativeCountError, StringRangeOutOfBoundsError, AllocationFailureError`

Returns the last `count` Unicode scalar values from `text`.

- `count == 0` returns `''`
- `count == text.length` returns the full string
- `StringNegativeCountError` — `count < 0`
- `StringRangeOutOfBoundsError` — `count > text.length`

### `string_extract_range(text: string, start: int64, end: int64): string errors StringRangeOrderError, StringRangeOutOfBoundsError, AllocationFailureError`

Returns the Unicode scalar range `[start, end)`.

- `start == end` returns `''`
- `[0, text.length)` returns the full string
- `StringRangeOrderError` — `end < start`
- `StringRangeOutOfBoundsError` — negative index or `end > text.length`

### `string_insert_at(text: string, scalar_index: int64, inserted: string): string errors StringRangeOutOfBoundsError, AllocationFailureError`

Returns a new string with `inserted` placed before the Unicode scalar at `scalar_index`.

- `scalar_index == 0` inserts at the beginning
- `scalar_index == text.length` appends at the end
- `StringRangeOutOfBoundsError` — negative index or `scalar_index > text.length`

### `string_delete_range(text: string, start: int64, end: int64): string errors StringRangeOrderError, StringRangeOutOfBoundsError, AllocationFailureError`

Returns a new string with the Unicode scalar range `[start, end)` removed.

- `start == end` returns the original text content in a new string value
- `StringRangeOrderError` — `end < start`
- `StringRangeOutOfBoundsError` — negative index or `end > text.length`

### `string_replace_range(text: string, start: int64, end: int64, replacement: string): string errors StringRangeOrderError, StringRangeOutOfBoundsError, AllocationFailureError`

Returns a new string with the Unicode scalar range `[start, end)` replaced by `replacement`.

- `start == end` inserts `replacement` at `start`
- `StringRangeOrderError` — `end < start`
- `StringRangeOutOfBoundsError` — negative index or `end > text.length`

### `terminal_text_cell_width(text: string): int64`

Returns the terminal display-cell width of `text` using Opalescent's Unicode terminal width policy. The current policy tracks Unicode 15.1-style extended grapheme behavior for combining marks, variation selectors, emoji modifiers, regional-indicator flag pairs, keycap sequences, and zero-width-joiner emoji sequences. Ambiguous-width scalars are treated as single-cell; CJK wide characters and supported emoji presentation scalars count as two cells.

### `terminal_text_clip_to_cells(text: string, max_cells: int64): string, int64 errors TerminalTextLayoutError, AllocationFailureError`

Clips `text` to the largest grapheme-boundary prefix that fits within `max_cells` terminal cells and returns `clipped, used_cells`.

- `TerminalTextLayoutError.NegativeCellLimit` (runtime leaf string: `NegativeCellLimit`) — `max_cells < 0`
- `AllocationFailureError` — allocating the clipped string fails
- Clipping never splits a combining sequence or zero-width-joiner emoji sequence

### `string_join(parts: string[], separator: string): string errors AllocationFailureError`

Returns one string made by placing `separator` between each element of `parts`. Use it for line rendering and simple accumulation.

```opal
let lines: string[] = ['a', 'b', 'c']
let text = propagate string_join(lines, '\n')
```

`string_join` now participates in explicit error handling because allocation may fail.

### `string_builder_new(): StringBuilder`

Creates an empty string builder. A builder is useful when repeated string concatenation would be noisy or inefficient.

### `string_builder_push(builder: StringBuilder, text: string): void errors BuilderFinishedError, AllocationFailureError`

Appends `text` to `builder`. It fails if the builder has already been finished or if the runtime cannot allocate storage for the appended text.

### `string_builder_finish(builder: StringBuilder): string errors BuilderFinishedError, AllocationFailureError`

Finishes the builder and returns the accumulated string. Calling push or finish again after finishing is an error.

## Random integer helpers

```opal
import random_int32, random_int64 from math
```

These return a pseudo-random value in the requested inclusive range. Only these two random integer functions are exported by `math`. Other runtime widths aren't imports. `sqrt`, `abs`, `sin` and `cos` have type signatures but aren't lowered as `math` imports by native code generation.

| Function | Description |
|---|---|
| `random_int32(min: int32, max: int32): int32` | Returns a pseudo-random signed 32-bit integer between `min` and `max`. |
| `random_int64(min: int64, max: int64): int64` | Returns a pseudo-random signed 64-bit integer between `min` and `max`. |

```opal
let roll = random_int32(1, 6)
print('roll: {roll}')
```

## Arrays and collections

```opal
import append, array_length, array_filled, reserve, clear from standard
```

Most users should prefer source-level array syntax and member operations. These helpers exist for lowering and library-style array construction.

### `.length` / `array_length`

`values.length` returns the number of elements in an array. Internally, the compiler may lower this through `array_length`.

```opal
let values: int32[] = [1, 2, 3]
print(values.length)
```

### `append<T>(array: T[], value: T): T[]`

Returns a new array with the extra element at the end. The original value remains usable. For in-place growth of a mutable binding, use `.push(value)`. See [arrays and nested rows](docs/arrays.md).

### `array_filled<T>(count: int64, value: T): T[]`

Creates an array of `count` elements, each initialized to `value`.

### `reserve<T>(array: T[], capacity: int64): T[]`

Returns an array with capacity reserved for at least `capacity` elements. This is a low-level helper for avoiding repeated reallocations.

### `clear<T>(array: T[]): T[]`

Returns an empty array of the same element type.

### String-array searches

Import `string_array_contains` and `string_array_find_index_or` from `standard`. Both are pure, infallible and compare complete elements literally, including empty strings. Neither changes the array.

- `string_array_contains(values: string[], value: string): boolean` — true on the first match, false for an empty array. `string_array_contains(['a', ''], '')` is true.
- `string_array_find_index_or(values: string[], value: string, fallback_index: int64): int64` — first zero-based index or the unchanged fallback on a miss. `string_array_find_index_or(['b', 'a', 'a'], 'a', -1)` returns 1.

[CFC](test-projects/cfc/src/limits.op) uses membership to reject duplicate keys and the first index to look up file overrides.

### Member operations

Arrays also support member-style operations such as:

```opal
let mutable values: int32[] = []
values.push(1)
values.push(2)
let last = values.pop()
let inserted = propagate values.insert(1 as int64, 9 as int32)
let updated, removed = propagate inserted.remove_at(0 as int64)
```

- `values.insert(index, value): T[] errors IndexOutOfBoundsError, AllocationFailureError` returns a new array with `value` inserted before zero-based `index`. `index == values.length` appends.
- `values.remove_at(index): updated: T[], removed: T errors IndexOutOfBoundsError, AllocationFailureError` returns a new array with the element removed and also returns the removed element.

Implemented/tested fixture areas include `array-map`, `array-filter`, `array-reduce`, `array-zip`, `array-pair`, and method-style array insert/remove fixtures under `test-projects/`.

### `.at(index: int64): T errors IndexOutOfBoundsError`

`values.at(index)` returns the element at a zero-based index. Negative, empty-array, and out-of-range accesses return `IndexOutOfBoundsError`, so callers must use `guard` or `propagate`.

```opal
let value = propagate values.at(0)
```

## Weak references

```opal
import weak_ref from standard
```

`weak_ref(value: T): Weak<T>` observes a reference-counted value without keeping it alive. Copies of a weak handle still observe the same referent. A weak handle to a string literal can always be upgraded because the literal has static lifetime.

Use `guard` to obtain an owned strong value. The `else` branch handles expiration:

```opal
let observer = weak_ref(values)
guard observer into live_values else expired =>
    print(expired)
    return void
print(live_values.length)
```

A guard expression can supply a fallback value of the same type, for example `let live_values = guard observer into upgraded else []`.

## Bytes

```opal
import bytes_new, bytes_length, bytes_count, bytes_to_hex, bytes_from_hex,
    bytes_concatenate, bytes_slice
from standard
```

`Bytes` is an opaque immutable byte buffer for binary data.

### `bytes_new(): Bytes`

Returns an empty `Bytes` value. Newer examples usually prefer propertyless construction:

```opal
let buffer: Bytes = new Bytes
```

### `bytes_length(buffer: Bytes): int32`

Returns the number of bytes in `buffer`. Source usually uses `buffer.length`, which lowers to this helper.

### `bytes_count(buffer: Bytes, value: uint8): int64`

Counts occurrences of one byte without decoding text, allocating a result buffer, or changing the input. An empty buffer returns zero. For example, count LF bytes, including those after embedded NULs:

```opal
let lf: uint8 = 10
let lines = bytes_count(buffer, lf)
```

### Binary search and comparison

Import these helpers from `standard`. All work on raw bytes, including values after a zero byte. They do not decode UTF-8 or allocate a result buffer. New byte offsets and fallback indexes are `int64` so they can represent positions beyond the `int32` limit of `bytes_slice` and `bytes_length`. Pass a `uint8` or a literal in 0–255 for a single byte. For a wider arithmetic expression, use a [checked conversion](#checked-numeric-conversions) first; the search does not implicitly narrow its operands.

| Signature | Behavior |
|---|---|
| `bytes_contains(buffer: Bytes, value: uint8): boolean` | True if the byte occurs; false for an empty buffer. Use this instead of counting all matches to test for a NUL. |
| `bytes_find_index_or(buffer: Bytes, value: uint8, fallback_index: int64): int64` | First zero-based byte offset. A miss, including an empty buffer, returns the supplied fallback. |
| `bytes_find_last_index_or(buffer: Bytes, value: uint8, fallback_index: int64): int64` | Last offset or the unchanged fallback. |
| `bytes_equals(left: Bytes, right: Bytes): boolean` | Exact equality by content and length. Two empty buffers are equal. Not a constant-time comparison. |
| `bytes_starts_with(buffer: Bytes, prefix: Bytes): boolean` | Match the leading bytes. An empty prefix matches; a longer one fails. |
| `bytes_ends_with(buffer: Bytes, suffix: Bytes): boolean` | Match the trailing bytes. An empty suffix matches; a longer one fails. |
| `bytes_at(buffer: Bytes, index: int64): uint8 errors IndexOutOfBoundsError` | Read a byte. A negative index, an empty buffer or an index at or beyond the length fails. |

```opal
import bytes_from_hex, bytes_contains, bytes_find_index_or, bytes_find_last_index_or, bytes_at from standard
import bytes_equals, bytes_starts_with, bytes_ends_with from standard

let data = propagate bytes_from_hex('00ff00')
let marker = propagate bytes_from_hex('00')
let nul: uint8 = 0
print(bytes_contains(data, nul))                 # true
print(bytes_find_index_or(data, nul, -1))        # 0
print(bytes_find_last_index_or(data, nul, -1))   # 2
let middle = propagate bytes_at(data, 1)         # 255
print(bytes_equals(data, marker))                # false
print(bytes_starts_with(data, marker))           # true
print(bytes_ends_with(data, marker))             # true
```

See the [binary query project](test-projects/binary-queries/src/main.op) for a complete program with error declarations.

### `bytes_to_hex(buffer: Bytes): string`

Encodes the buffer as lowercase hexadecimal text.

### `bytes_from_hex(text: string): Bytes errors HexDecodeError`

Decodes hexadecimal text into bytes. It accepts uppercase and lowercase hex digits and fails for odd-length input or non-hex characters.

### `bytes_concatenate(left: Bytes, right: Bytes): Bytes`

Returns a new buffer containing `left` followed by `right`.

### `bytes_slice(source: Bytes, start: int32, end: int32): Bytes errors SliceRangeError`

Returns bytes in the half-open range `[start, end)`. It fails when the range is inverted or outside the buffer.

```opal
guard bytes_from_hex('deadbeef') into data else err =>
    print(err)
    propagate err

let rendered = bytes_to_hex(data)
print(rendered)
```

## Filesystem path helpers

```opal
import path_from, join_path_components, path_parent_directory,
    path_file_name, path_file_extension, normalize_path,
    path_to_string, absolute_path_sync
from standard
```

Filesystem APIs use `FilesystemPath` rather than plain strings for most operations.

### `path_from(raw: string): FilesystemPath`

Wraps a raw string as a filesystem path.

### `join_path_components(base: FilesystemPath, components: string[]): FilesystemPath`

Joins a base path with one or more child components and normalizes separators.

### `path_parent_directory(path: FilesystemPath): FilesystemPath`

Returns the parent directory of `path`.

### `path_file_name(path: FilesystemPath): string`

Returns the final path component, or an empty string when there is no file name.

### `path_file_extension(path: FilesystemPath): string`

Returns the text after the final dot in the file name, or an empty string if no extension exists.

### `normalize_path(path: FilesystemPath): FilesystemPath`

Normalizes path syntax by removing redundant separators and resolving simple `.` and `..` segments where possible.

### `path_to_string(path: FilesystemPath): string`

Returns the string representation of a filesystem path.

### `absolute_path_sync(path: FilesystemPath): FilesystemPath errors InvalidPathError, PermissionDeniedError`

Resolves `path` to an absolute path using the host filesystem. It can fail when the path is invalid or inaccessible.

```opal
let root = path_from('test-projects')
let project = join_path_components(root, ['hello-world', 'src', 'main.op'])
print(path_to_string(project))
```

## Reading files

```opal
import read_contents_sync, read_text_sync, read_first_line_sync,
    read_lines_sync, read_bytes_at_offset_sync
from standard
```

### `read_contents_sync(path: FilesystemPath): Bytes errors FileNotFoundError, PermissionDeniedError, ReadFailureError, IsADirectoryError, InvalidPathError`

Reads the whole file as raw bytes.

### `read_text_sync(path: FilesystemPath): string errors FileNotFoundError, PermissionDeniedError, ReadFailureError, IsADirectoryError, InvalidPathError, InvalidUtf8Error`

Reads the whole file as UTF-8 text. It fails with `InvalidUtf8Error` if the bytes are not valid UTF-8.

### `read_first_line_sync(path: FilesystemPath): string errors FileNotFoundError, PermissionDeniedError, IsADirectoryError, InvalidUtf8Error, OffsetOutOfRangeError, ReadFailureError`

Reads and returns the first line of a text file.

### `read_lines_sync(path: FilesystemPath): string[] errors FileNotFoundError, PermissionDeniedError, ReadFailureError, IsADirectoryError, InvalidPathError, InvalidUtf8Error`

Reads a UTF-8 text file and returns its lines as a string array.

### `read_bytes_at_offset_sync(path: FilesystemPath, offset: int64, count: int64): Bytes errors FileNotFoundError, PermissionDeniedError, ReadFailureError, OffsetOutOfRangeError, InvalidPathError`

Reads `count` bytes beginning at `offset`. It fails if the range is outside the file.

Beginner rule: use `read_text_sync` or `read_lines_sync` for human text, and `read_contents_sync` for binary data.

## Writing files

```opal
import write_contents_sync, write_text_sync, write_contents_atomic_sync,
    write_text_atomic_sync, append_contents_sync, append_text_sync,
    write_bytes_at_offset_sync
from standard
```

### `write_contents_sync(path: FilesystemPath, content: Bytes): void errors PermissionDeniedError, WriteFailureError, IsADirectoryError, InvalidPathError, FilesystemFullError`

Overwrites a file with raw bytes, creating it when the platform permits.

### `write_text_sync(path: FilesystemPath, text: string): void errors PermissionDeniedError, WriteFailureError, IsADirectoryError, InvalidPathError, FilesystemFullError`

Overwrites a file with UTF-8 text.

### `write_contents_atomic_sync(path: FilesystemPath, content: Bytes): void errors PermissionDeniedError, WriteFailureError, IsADirectoryError, InvalidPathError, FilesystemFullError`

Writes bytes through a temporary file and replaces the target, reducing the chance of leaving partial output.

### `write_text_atomic_sync(path: FilesystemPath, text: string): void errors PermissionDeniedError, WriteFailureError, IsADirectoryError, InvalidPathError, FilesystemFullError`

Text version of the atomic write operation.

### `append_contents_sync(path: FilesystemPath, content: Bytes): void errors FileNotFoundError, PermissionDeniedError, WriteFailureError, IsADirectoryError, InvalidPathError, FilesystemFullError`

Appends raw bytes to an existing file.

### `append_text_sync(path: FilesystemPath, text: string): void errors FileNotFoundError, PermissionDeniedError, WriteFailureError, IsADirectoryError, InvalidPathError, FilesystemFullError`

Appends text to an existing file.

### `write_bytes_at_offset_sync(path: FilesystemPath, offset: int64, content: Bytes): void errors FileNotFoundError, PermissionDeniedError, WriteFailureError, OffsetOutOfRangeError, InvalidPathError, FilesystemFullError`

Writes bytes at a specific file offset. It fails when the offset is invalid or outside the allowed range.

## File management

```opal
import create_file_sync, delete_file_sync, copy_file_sync, move_path_sync,
    path_exists_sync
from standard
```

### `create_file_sync(path: FilesystemPath): void errors FileAlreadyExistsError, PermissionDeniedError, CreateFailureError, InvalidPathError, FilesystemFullError`

Creates a new empty file and fails if the file already exists.

### `delete_file_sync(path: FilesystemPath): void errors FileNotFoundError, PermissionDeniedError, DeleteFailureError, IsADirectoryError, InvalidPathError`

Deletes a file. It fails if the path is missing or points to a directory.

### `copy_file_sync(source: FilesystemPath, destination: FilesystemPath): void errors FileNotFoundError, PermissionDeniedError, CopyFailureError, IsADirectoryError, InvalidPathError, FilesystemFullError`

Copies one file to another path.

### `move_path_sync(source: FilesystemPath, destination: FilesystemPath): void errors FileNotFoundError, PermissionDeniedError, MoveFailureError, FileAlreadyExistsError, InvalidPathError`

Moves or renames a path.

### `path_exists_sync(path: FilesystemPath): boolean errors PermissionDeniedError, InvalidPathError`

Returns whether a path exists, while still surfacing permission and invalid-path failures.

## Metadata and directories

```opal
import file_size_sync, read_metadata_sync, read_metadata_nofollow_sync, create_directory_sync,
    create_directory_recursive_sync, delete_directory_sync,
    delete_directory_recursive_sync, list_directory_sync, is_file_sync,
    is_file_nofollow_sync, is_directory_sync, is_directory_nofollow_sync
from standard
```

### `file_size_sync(path: FilesystemPath): int64 errors FileNotFoundError, PermissionDeniedError, MetadataUnavailableError, InvalidPathError`

Query the current byte size from host metadata without reading file contents. Follows symlinks. An empty regular file returns zero; a failed lookup never fabricates a size. Directory and special-file sizes are host metadata, not readable lengths. Check actual data length if a file might change between the query and a read.

- `FileNotFoundError` — missing path or dangling link.
- `PermissionDeniedError` — the host refused access.
- `InvalidPathError` — empty or invalid path, including a non-directory ancestor reported by the host.
- `MetadataUnavailableError` — other failures obtaining a representable size.

```opal
import file_size_sync, path_from from standard
import type FilesystemMetadataErrors from standard.errors

let readme_size = f(): int64 errors FilesystemMetadataErrors =>
    return propagate file_size_sync(path_from('README.md'))
```

See [file-size](test-projects/file-size/src/main.op) for command-line usage.

### `read_metadata_sync(path: FilesystemPath): FileMetadata errors FileNotFoundError, PermissionDeniedError, MetadataUnavailableError, InvalidPathError`

Reads metadata such as size, directory status, symlink status, and modification time.

### `read_metadata_nofollow_sync(path: FilesystemPath): FileMetadata errors FileNotFoundError, PermissionDeniedError, MetadataUnavailableError, InvalidPathError`

Reads metadata without following symlinks.

### `create_directory_sync(path: FilesystemPath): void errors FileAlreadyExistsError, PermissionDeniedError, CreateFailureError, InvalidPathError, FilesystemFullError`

Creates one directory and fails if it already exists.

### `create_directory_recursive_sync(path: FilesystemPath): void errors PermissionDeniedError, CreateFailureError, InvalidPathError, FilesystemFullError`

Creates a directory and any missing parents.

### `delete_directory_sync(path: FilesystemPath): void errors DirectoryNotFoundError, PermissionDeniedError, DeleteFailureError, DirectoryNotEmptyError, IsNotADirectoryError, InvalidPathError`

Deletes an empty directory.

### `delete_directory_recursive_sync(path: FilesystemPath): void errors DirectoryNotFoundError, PermissionDeniedError, DeleteFailureError, IsNotADirectoryError, InvalidPathError`

Deletes a directory tree recursively.

### `list_directory_sync(path: FilesystemPath): FilesystemPath[] errors DirectoryNotFoundError, PermissionDeniedError, ReadFailureError, IsNotADirectoryError, InvalidPathError`

Returns the entries inside a directory as filesystem paths.

### `is_file_sync(path: FilesystemPath): boolean errors PermissionDeniedError, InvalidPathError`

Returns true if the path resolves to a regular file, following symlinks. Directories, devices, sockets and named pipes are not regular files.

### `is_file_nofollow_sync(path: FilesystemPath): boolean errors PermissionDeniedError, InvalidPathError`

Returns true if the path itself is a regular file without following symlinks.

### `is_directory_sync(path: FilesystemPath): boolean errors PermissionDeniedError, InvalidPathError`

Returns true if the path is a directory, following symlinks.

### `is_directory_nofollow_sync(path: FilesystemPath): boolean errors PermissionDeniedError, InvalidPathError`

Returns true if the path itself is a directory without following symlinks.

## Stdout writer and terminal APIs

```opal
import print_text_sync, flush_standard_output_sync, stdout_writer,
    writer_write_sync, writer_flush_sync, stdout_terminal,
    terminal_supports_ansi, terminal_clear_screen_on_sync,
    terminal_move_cursor_on_sync, terminal_draw_rows_sync,
    terminal_clear_screen_sync, terminal_move_cursor_sync
from standard
```

These functions are useful for programs that need more control than `print`.

### `print_text_sync(text: string): void errors WriteFailureError, SinkClosedError`

Writes text to standard output without adding a newline.

### `flush_standard_output_sync(): void errors FlushFailureError, SinkClosedError`

Flushes standard output.

### `stdout_writer(): StdoutWriter errors StandardOutputHandleError`

Returns a writer handle for standard output; callers must handle coordinator acquisition failures.

### `writer_write_sync(writer: StdoutWriter, text: string): void errors WriteFailureError, SinkClosedError`

Writes text through a writer handle.

### `writer_flush_sync(writer: StdoutWriter): void errors FlushFailureError, SinkClosedError`

Flushes a writer handle.

### `stdout_terminal(): StdoutTerminal errors StandardOutputHandleError`

Returns a terminal handle for standard output; callers must handle coordinator acquisition failures.

### `terminal_supports_ansi(terminal: StdoutTerminal): boolean errors StandardOutputCapabilityError`

Returns whether the terminal supports ANSI control sequences; stale or unavailable leases are reported through `StandardOutputCapabilityError`.

### `terminal_clear_screen_on_sync(terminal: StdoutTerminal): void errors TerminalWriteFailureError, SinkClosedError`

Clears the screen for the given terminal handle.

### `terminal_move_cursor_on_sync(terminal: StdoutTerminal, row: int32, column: int32): void errors TerminalWriteFailureError, InvalidCursorPositionError, SinkClosedError`

Moves the cursor for the given terminal handle. Invalid row or column values fail with `InvalidCursorPositionError`.

### `terminal_draw_rows_sync(terminal: StdoutTerminal, rows: string[]): void errors TerminalWriteFailureError, SinkClosedError`

Draws multiple rows to the terminal.

### `terminal_clear_screen_sync(): void errors TerminalWriteFailureError, SinkClosedError`

Convenience form that clears standard output's terminal.

### `terminal_move_cursor_sync(row: int32, column: int32): void errors TerminalWriteFailureError, InvalidCursorPositionError, SinkClosedError`

Convenience form that moves the cursor on standard output's terminal.

The Game of Life project uses this family to redraw the terminal. See `test-projects/game-of-life-full/src/render.op`.

## Terminal session/input APIs

Import session functions from `standard.terminal`, chord handling from `standard.terminal.chords` and cancellation helpers such as `cancellation_source_new` and `cancellation_token` from `standard.system`. The [terminal editor](test-projects/terminal-simple-editor/src/main.op) shows how these work together. For scripted events see the [fake backend fixture](test-projects/terminal-generated-fake-backend/src/main.op).

The selected terminal session/input v1 is the `typed-event-session` proposal. The current branch implements the Rust runtime/stdlib model for owning the process interactive standard-input/raw-output terminal pair through a coordinator, exposing typed `TerminalInputEvent` values, requiring explicit `TrustedTerminalOutput` or `SafeTerminalDiagnosticOutput` for session writes, and rejecting legacy standard I/O while a session owns the terminal. Generated Opalescent programs lower session open/read/write/flush/close, size/capability queries, high-level rendering helpers (`terminal_session_clear_screen_sync`, `terminal_session_move_cursor_sync`, `terminal_session_draw_rows_sync`, `terminal_session_bell_sync`, cursor visibility, and cursor shape), pause/resume, deterministic fake-backend scripted events, diagnostic write/format declarations, and the editor-relevant chord-router subset. Production generated fixtures do not yet construct structured `TerminalDiagnostic` objects; current diagnostic fixture coverage is declarations/status coverage. Generated applications always use the production terminal backend. Scripted events are available only in separately linked integration fixtures; environment variables cannot switch an ordinary program to a fake terminal. There is intentionally no `terminal_session_output_terminal` or `AcquireOutputTerminal` API.

Supported implementation surfaces include selected session lifecycle, one-event reads, pause/resume workflow, Linux and Windows backend contracts, safe diagnostic output/write declarations, deterministic fake backend support, and the companion terminal chord router under `standard.terminal.chords`. Windows process-control remains unavailable and returns the unsupported-host contract from the process-control prerequisite; it is not synthesized as terminal input.

Historical alternatives such as portable input packet streams or batched event pumps remain archived proposal records only. Use the selected declarations in `docs/design/stdlib-proposals/terminal-session-input/typed-event-session/typed_event_session.types.op` and `terminal_chords.types.op` as the source of truth.

## Coarse locality

Import `locality_supported` and `approximate_locality` from `standard`. The first checks whether the current host supplies a bounded snapshot. It does not request location access. Prefer a user override; otherwise ask permission to use **and disclose** the locality before calling `approximate_locality(consent)`.

The result is a `string[]` containing a city and, if available, a second region field. Errors are `LocalityDeniedError` (including `false` consent), `LocalityUnsupportedError`, `LocalityUnavailableError` and `AllocationFailureError`. Standalone runs without a provider report unsupported. The runtime never infers a city from an IP address or time zone.

An embedding host may install a current, permission-checked `OpalLocalitySnapshot` on its owner thread through `opal_std_install_locality` (`runtime/opal_locality_host.h`). The runtime copies bounded fields, not callbacks or device handles. Clear with `NULL` on expiry or revocation. Snapshots do not carry across run generations. No platform lookup runs on the scheduler.

## Local deadlines and cancellation (`standard.async`)

These operations run on the local scheduler. Constructing a cold promise evaluates its arguments but does not start the operation. Use `timeout` **before** starting work. To stop work you already started, pass its handle to `cancel_operation` instead. Neither operation takes ownership of a native thread or an external process.

### `group.finish()` and `group.finish(report_ms)`

Both forms seal a scoped task group against new submissions and wait for the admitted work. Use `propagate await group.finish(500)` to report pending task IDs, resources and last progress every 500 milliseconds while the join is pending. The interval must be positive (`int32` milliseconds); otherwise the call fails with `InvalidDurationError` before sealing admission.

The reporting interval is not a deadline. It does not cancel work, interrupt cleanup or replace an explicit `shutdown_gracefully(grace_ms, cleanup_ms)` deadline. In `small-database-extended`, the listeners stop first. The database group then reports slow writes while it finishes the requests already in its queue, including any `SAVE` still publishing its snapshot.

### `threaded` (worker-call syntax)

> **`threaded`** prepares an isolated call on the runtime’s worker pool. `start` schedules it; `await` starts it if needed and waits for the result. The compiler rejects unsafe sharing of mutable state. No dedicated thread, fixed thread identity or separate CPU core is guaranteed. Use it on a synchronous call, not a function declaration.

```opal
# Parallel: two independent synchronous computations may run on different cores.
let left_job = start threaded checksum(left_bytes)
let right_job = start threaded checksum(right_bytes)
let left = await left_job
let right = await right_job
```

The caller chooses where to run the computation. `threaded checksum(data)` evaluates `data` locally and prepares a cold promise. `await threaded checksum(data)` starts it and waits. `threaded f(...)` is not a declaration form.

A `StringBuilder` is a mutable handle local to its owner. Pass immutable input and build the text inside the worker instead of sharing the builder:

```opal
let builder = string_builder_new()
let job = start threaded fill_builder(builder)  # rejected: mutable local handle
```

### Choosing where work runs

| Operation | Use it for | What crosses the boundary |
| --- | --- | --- |
| `start` on an async call | Overlapping local I/O | A child of the current scope; no new thread |
| `threaded compute(input)` | Independent CPU work | Checked synchronous target and owned inputs |
| `map_threaded(inputs, compute)` | Bounded parallel work in input order | One checked call per element; fallible calls produce ordered settlements |
| `run_blocking(legacy, input)` | Certified synchronous code that may block | A separate bounded pool; cancellation joins a running call |
| `isolated compute(input)` | A call that may require forced termination | A registered entry and bounded serialized values in a fresh process |

Use `share_bytes(data)` from `standard.async` to reuse immutable backing across workers. Each worker owns its own view. The initial promotion can copy data; the result preserves all bytes, including zeroes. See [parallel counting](test-projects/async-worker-bytes/src/main.op) and [blocking calls](test-projects/async-run-blocking/src/main.op).

An uninterruptible blocking call cannot be placed under a deadline. On Linux with glibc 2.34 or newer, [isolated calls](test-projects/async-isolated/src/main.op) can run a checked synchronous or async entry. The child does not inherit application files, sockets or the terminal. Isolation is not a security sandbox. Unsupported launches fail closed. Handle `ProcessLaunchError`, `ProcessTransferError`, `ProcessCommunicationError` and `ProcessUnexpectedExitError` in addition to the entry's declared failures.

Use a named entry with scalar or string arguments, a single scalar, string or `void` result, and at most one declared application error. `Bytes` and shared worker views cannot cross this process boundary.

Process cancellation first requests a cooperative stop. After grace the supervisor can terminate the child and must reap it before returning. Forced termination can skip **child** cleanup. Parent cleanup still runs. If the child reports a [cleanup failure](test-projects/async-isolated-stop-notes/src/main.op) before exit, a timeout stays primary and the failure appears in its suppressed errors. Treat a lost reply as an unknown outcome, not permission to retry a write.

### `timeout(operation, milliseconds)`

> **`timeout(operation, milliseconds)` sets a deadline, not a maximum wait.** The clock starts when the wrapper starts. If the deadline wins, the runtime requests cancellation and waits for the operation, its children and cleanup to finish before returning `TimeoutError`. A 5,000 ms timeout can therefore take longer than five seconds. Cancellation cannot undo an accepted write.

The wrapper consumes a cold promise and returns another cold promise with the same success results and the original errors plus `InvalidDurationError` and `TimeoutError`. A negative duration is invalid. Zero expires without running the operation. A result at the exact deadline counts as late.

```opal
import sleep_ms, timeout from standard.async

##
  Description: Start the timer and its deadline together at await.
##
entry main = async f(): void errors InvalidDurationError, TimeoutError =>
    let pending = timeout(sleep_ms(10), 5000)
    propagate await pending
    return void
```

### `await cancel_operation(operation)`

> **`await cancel_operation(operation)`** asks this started operation and its children to stop, then waits until they have finished and released their resources. It consumes the handle. It cannot undo a write or forcibly stop a thread. A completed success is discarded. Use `guard` or `propagate` for errors remaining on the handle. Failures covered by `start propagate` already propagate through the owner.

```opal
import cancel_operation, sleep_ms from standard.async

##
  Description: Stop a started timer and observe any committed failure.
##
entry main = async f(): void errors InvalidDurationError =>
    let pending = start independent sleep_ms(60000)
    propagate await cancel_operation(pending)
    return void
```

## Time APIs

```opal
import sleep_ms_sync, frame_clock_new, frame_clock_wait_next_sync from standard
```

### `sleep_ms_sync(milliseconds: int32): void errors InvalidDurationError`

Blocks the current thread for the requested number of milliseconds. Negative or otherwise invalid durations fail.

### `frame_clock_new(frames_per_second: int32): FrameClock errors InvalidFrameRateError`

Creates a frame clock for fixed-rate loops. Invalid frame rates fail.

### `frame_clock_wait_next_sync(clock: FrameClock): void errors InvalidFrameRateError`

Waits until the next frame deadline for the frame clock and updates the next deadline.

Source syntax usually constructs `FrameClock` with `new FrameClock:` rather than calling `frame_clock_new` directly:

```opal
let clock = propagate new FrameClock:
    frames_per_second: 15
propagate frame_clock_wait_next_sync(clock)
```

## Process module

The `process` module provides functions for interacting with the current process, including environment variables, working directory, and process termination.

```opal
import current_working_directory_sync,
    current_executable_path_sync,
    current_executable_directory_sync,
    set_current_working_directory_sync,
    get_environment_variable,
    get_environment_variable_or,
    environment_variable_exists,
    exit_process
from process
```

### `current_working_directory_sync(): FilesystemPath`

Returns the absolute path of the current working directory.

**Errors:** `PermissionDeniedError`, `InvalidPathError`, `CurrentWorkingDirectoryUnavailableError`

### `current_executable_path_sync(): FilesystemPath`

Returns the absolute path of the currently running executable.

**Errors:** `PermissionDeniedError`, `InvalidPathError`, `CurrentExecutablePathUnavailableError`

### `current_executable_directory_sync(): FilesystemPath`

Returns the absolute path of the directory containing the currently running executable. This is derived from the executable path.

**Errors:** `PermissionDeniedError`, `InvalidPathError`, `CurrentExecutablePathUnavailableError`

### `set_current_working_directory_sync(path: FilesystemPath): void`

Changes the current working directory to `path`.

**Errors:** `FileNotFoundError`, `PermissionDeniedError`, `IsNotADirectoryError`, `InvalidPathError`

### `get_environment_variable(name: string): string`

Returns the value of the environment variable `name`.

**Errors:** `EnvironmentVariableNotFoundError`, `InvalidEnvironmentVariableNameError`, `InvalidUtf8Error`

### `get_environment_variable_or(name: string, default_value: string): string`

Returns the value of the environment variable `name`, or `default_value` if the variable is not found.

**Errors:** `InvalidEnvironmentVariableNameError`, `InvalidUtf8Error`

### `environment_variable_exists(name: string): boolean`

Returns whether the environment variable `name` exists.

**Errors:** `InvalidEnvironmentVariableNameError`

### `exit_process(code: int32): void`

Immediately terminates the current process with the given exit code.

**Footgun:** This function currently returns `void` but should be treated as if it never returns. Portable shell-facing exit codes should be low nonnegative values (e.g., `42`).

```opal
exit_process(42)
```

## Internal runtime helpers

These names appear in the compiler/runtime registry but are not normal user-facing functions. They exist so generated programs can call the correct runtime entry points.

| Helper | Purpose |
|---|---|
| `printf` | Declares C `printf` for low-level formatted output. |
| `print_string` | Runtime helper for printing strings. |
| `print_int8`, `print_int16`, `print_int32`, `print_int64` | Runtime helpers for printing signed integers. |
| `print_uint8`, `print_uint16`, `print_uint32`, `print_uint64` | Runtime helpers for printing unsigned integers. |
| `print_float32`, `print_float64` | Runtime helpers for printing floats. |
| `array_length` | Lowering helper for array length. Prefer `.length` in source. |
| `opal_array_bounds_error` | Reports generated-code array bounds failures. |
| `opal_runtime_error` | Reports generated-code runtime failures. |

## Standard-library named error sets

Function signatures above deliberately list the precise leaf errors their implementation can emit. Named error sets in `standard.errors` are compatibility-preserving aliases: a set may be used in an `errors` clause to cover exactly its listed leaves, without changing the function's emitted leaf set.

Every individual leaf remains valid. For example, `errors HexDecodeError` is still accepted even though `BytesErrors` covers `HexDecodeError` and `SliceRangeError`. Singleton sets such as `ParseErrors` and `IndexAccessErrors` are available for consistency, but the linter does not force them over direct leaf spelling.

The table highlights common sets. The [compiler registry](src/type_system/error_families/data.rs) lists every canonical set, its members, warning eligibility and compatibility aliases, including more specific filesystem, terminal and process-control groups.

| Canonical set | Exact leaf members | Suggestion warning |
|---|---|---:|
| `ParseErrors` | `ParseError` | No |
| `BytesErrors` | `HexDecodeError`, `SliceRangeError` | Yes |
| `StringSearchErrors` | `StringEmptySearchTextError`, `StringPatternNotFoundError` | Yes |
| `StringRangeErrors` | `StringNegativeCountError`, `StringRangeOutOfBoundsError`, `StringRangeOrderError` | Yes |
| `StringBuilderErrors` | `BuilderFinishedError`, `AllocationFailureError` | Yes |
| `StdoutWriterErrors` | `WriteFailureError`, `FlushFailureError`, `SinkClosedError` | Yes |
| `TerminalControlErrors` | `TerminalWriteFailureError`, `InvalidCursorPositionError`, `SinkClosedError` | Yes |
| `TimeErrors` | `InvalidDurationError`, `InvalidFrameRateError` | Yes |
| `ProcessPathErrors` | `PermissionDeniedError`, `InvalidPathError`, `CurrentWorkingDirectoryUnavailableError`, `CurrentExecutablePathUnavailableError`, `FileNotFoundError`, `IsNotADirectoryError` | Yes |
| `ProcessEnvErrors` | `EnvironmentVariableNotFoundError`, `InvalidEnvironmentVariableNameError`, `InvalidUtf8Error` | Yes |
| `FilesystemPathErrors` | `InvalidPathError`, `PermissionDeniedError` | Yes |
| `FilesystemReadErrors` | `FileNotFoundError`, `PermissionDeniedError`, `ReadFailureError`, `IsADirectoryError`, `InvalidPathError`, `InvalidUtf8Error`, `OffsetOutOfRangeError` | Yes |
| `FilesystemWriteErrors` | `FileNotFoundError`, `PermissionDeniedError`, `WriteFailureError`, `IsADirectoryError`, `InvalidPathError`, `FilesystemFullError`, `OffsetOutOfRangeError` | Yes |
| `FilesystemCreateErrors` | `FileAlreadyExistsError`, `PermissionDeniedError`, `CreateFailureError`, `InvalidPathError`, `FilesystemFullError` | Yes |
| `FilesystemDeleteErrors` | `FileNotFoundError`, `PermissionDeniedError`, `DeleteFailureError`, `IsADirectoryError`, `InvalidPathError` | Yes |
| `FilesystemDirectoryDeleteErrors` | `DirectoryNotFoundError`, `PermissionDeniedError`, `DeleteFailureError`, `DirectoryNotEmptyError`, `IsNotADirectoryError`, `InvalidPathError` | Yes |
| `FilesystemCopyMoveErrors` | `FileNotFoundError`, `PermissionDeniedError`, `CopyFailureError`, `MoveFailureError`, `IsADirectoryError`, `FileAlreadyExistsError`, `InvalidPathError`, `FilesystemFullError` | Yes |
| `FilesystemMetadataErrors` | `FileNotFoundError`, `PermissionDeniedError`, `MetadataUnavailableError`, `InvalidPathError` | Yes |
| `FilesystemListErrors` | `DirectoryNotFoundError`, `PermissionDeniedError`, `ReadFailureError`, `IsNotADirectoryError`, `InvalidPathError` | Yes |
| `FilesystemErrors` | The union of the filesystem leaves above, plus registered-but-unproduced `LineOutOfRangeError` and `SetPermissionsError` | No |
| `IndexAccessErrors` | `IndexOutOfBoundsError` | No |

A complete explicit leaf list may produce a non-fatal warning that suggests the applicable set. This is guidance only: it never rewrites source, never rejects a declaration, and never turns a valid manual leaf declaration into an error. Compatibility aliases using older singular names remain importable but are not preferred in new code.

```opal
import bytes_from_hex from standard
import type BytesErrors from standard.errors

let decode = f(text: string): Bytes errors BytesErrors =>
    return propagate bytes_from_hex(text)

let decode_with_leaf = f(text: string): Bytes errors HexDecodeError =>
    return propagate bytes_from_hex(text)
```

If a function lists an error type, the compiler expects callers to handle or propagate it.

## Native testing helpers (test artifacts only)

`standard.testing` provides explicit temporary-directory operations, the opaque
normal-application executable descriptor, synchronous POSIX PTY process drivers,
and `attach_text(mutable ref context, name, text)` diagnostics. These imports are
rejected in production modules. World cleanup is explicit; none of these helpers
implements leak protection or resource discovery. See the [native testing guide](docs/native-testing.md)
for test syntax and runnable examples, and the companion references for
[workspace operations](docs/native-testing-workspaces.md), [PTY operations](docs/native-testing-terminal.md),
and [attachments](docs/native-testing-reports.md).

## Planned standard-library areas

The following are proposal areas, not finished public APIs:

- Regex
- Crypto hashing
- Network/HTTP
- Subprocess execution
- Serialization
- Compression
- UUIDs
- Property testing and snapshot-testing extensions beyond the implemented native scenario/World framework
- Expanded time/date APIs

See `docs/design/stdlib-proposals/` for design drafts.
