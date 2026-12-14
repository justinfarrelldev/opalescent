# Everyday String, Byte and File Helpers

## Overview

**Selected.** [Standard library reference](../../../../../STDLIB.md) · [Implementation checklist](../../../../../plans/checklists/everyday-helpers.md). This proposal adds 30 functions to `standard` in three independently reviewed batches. Before these additions, CFC took two fallible slices to decide whether a filename ends in `.rs` but not `_test.rs`. The database lexer searched alphabet strings to recognize letters. Neither task should need an index, a temporary substring or a range error.

The proposal separates questions about existing data from operations that build new values or access the filesystem. See [text](./everyday_helpers.op) and [binary examples](./binary_helpers.op) for a call to every proposed function and [the comparison](../COMPARISON.md) for the trade-offs.

## Assumes

- Follow [naming rule 14](../../README.md#style-rules-summary-18-binding-rules): `string_ends_with` works in memory, like `string_is_blank`. Only `file_size_sync` reads from the host. Fallibility alone does not imply `_sync`.
- String comparisons are literal, case-sensitive Unicode scalar comparisons unless explicitly marked ASCII-insensitive. No normalization. Positions and counts use `int64`; new byte indexes also use `int64` because buffers can exceed `int32` (existing `bytes_slice` stays unchanged). Use `Bytes` for embedded zeros; these contracts cover representable strings only.
- Signatures below list all leaf errors. Add one leaf, `StringEmptyInputError`, for a transformation given `text is ''`. Keep `StringEmptySearchTextError` for an empty pattern. No implicit imports.

### Review decisions: names and empty values

- `string_equals_ignoring_ascii_case` reads as a comparison with a qualification. The original `string_equals_ignore_ascii_case` followed Rust’s [`eq_ignore_ascii_case`](https://doc.rust-lang.org/std/primitive.str.html#method.eq_ignore_ascii_case), not an existing Opalescent case-comparison convention. Only ASCII letters fold; non-ASCII text is allowed.
- Keep `string_find_last_index_or`. It is the reverse counterpart of `string_find_index_or`. Read it as “find the last index, or return the fallback.” For example, `string_find_last_index_or('a/b/c', '/', -1)` returns 3; for `'abc'` it returns -1. `get_environment_variable_or` uses the same fallback convention. Unlike Python’s [`rfind`](https://docs.python.org/3/library/stdtypes.html#str.rfind), the caller chooses the fallback. Unlike Opalescent’s `string_find_last_index_of_text`, a miss is not an error.
- **Predicates and fallback searches (not `bytes_at` or metadata):** empty values are data. A check on an empty filename, collection or byte buffer should not require a guard. Empty boundary patterns match; empty interior searches do not. This deliberately retains the existing fallback convention. The alternative is to reject empty patterns even on predicates, which would make CFC’s literal suffix checks fallible again.
- **Transformations (batch 2):** reject empty source text for stripping, splitting, replacement and repetition. Trimming and case conversion accept empty text and return `''`, just like trimming an all-whitespace line. For example, stripping `.rs` from `.rs` succeeds with `''`, which can be lowercased directly. This is stricter than existing `string_trim_whitespace` and [Python splitting](https://docs.python.org/3/library/stdtypes.html#str.split). It catches unexpected emptiness but also affects ordinary blank lines. Whitespace-only input is nonempty.
- **Other arguments:** reject empty search text, separators and affixes on transformations. Keep `''` as a deliberate replacement (delete the matched text), as in [.NET `String.Replace`](https://learn.microsoft.com/en-us/dotnet/standard/base-types/trimming#replace). Keep zero copies of nonempty text valid, like `string_take_prefix(text, 0)`. No existing APIs change.

## Syntax Design

Use ordinary named imports and calls. No new syntax.

```opal
import string_starts_with, string_ends_with from standard

let included = f(name: string): boolean =>
    if name is 'tests.rs' or string_starts_with(name, 'test_'):
        return false
    return string_ends_with(name, '.rs') and not string_ends_with(name, '_test.rs')
```

### Batch 1 — Ask about text without allocating

An empty prefix or suffix matches every string. For searches *inside* text, empty search text means no match, consistent with `string_find_index_or`. A longer pattern never matches a shorter input.

| Proposed signature | Contract |
|---|---|
| `string_starts_with(text: string, prefix: string): boolean` | Match at the beginning only. |
| `string_ends_with(text: string, suffix: string): boolean` | Match at the end only. |
| `string_contains(text: string, search_text: string): boolean` | True if a nonempty pattern occurs anywhere. |
| `string_count(text: string, search_text: string): int64` | Count non-overlapping matches from the left. `aaa` contains one `aa`; empty search returns zero. |
| `string_find_last_index_or(text: string, search_text: string, fallback_index: int64): int64` | Last start position, including overlaps (`aaa`, `aa` → 1). Return the supplied fallback on empty search or miss. |
| `string_is_ascii(text: string): boolean` | Every scalar is ASCII. True for empty text. |
| `string_is_ascii_letter(text: string): boolean` | Exactly one `A`–`Z` or `a`–`z`. |
| `string_is_ascii_digit(text: string): boolean` | Exactly one `0`–`9`. |
| `string_is_ascii_digits(text: string): boolean` | One or more ASCII decimal digits. No sign or whitespace; no numeric range check. |
| `string_equals_ignoring_ascii_case(left: string, right: string): boolean` | Compare after folding ASCII letters only. `Aé` equals `aé`, not `aÉ`. |

### Batch 2 — Transform and split text

Each result is an owned value, even on a no-op. Trimming and whitespace splitting use the same Unicode `White_Space` table as `string_is_blank`. Validate patterns and counts before allocating. An unrepresentable output size is an allocation failure, never a wrapped size.

Where declared, check empty source first, then an empty pattern or negative count, then allocation. Thus `string_repeat('', 0)` and `string_repeat('', -1)` both fail with `StringEmptyInputError`.

| Proposed signature | Contract |
|---|---|
| `string_strip_prefix(text: string, prefix: string): string errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Remove one matching prefix. Empty prefix fails; a nonempty miss leaves content unchanged. |
| `string_strip_suffix(text: string, suffix: string): string errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Remove one matching suffix. `a.rs.rs` becomes `a.rs` for `.rs`. Empty suffix fails; a nonempty miss leaves content unchanged. |
| `string_trim_leading_whitespace(text: string): string errors AllocationFailureError` | Remove only the initial whitespace run. All whitespace → `''`. |
| `string_trim_trailing_whitespace(text: string): string errors AllocationFailureError` | Remove only the final whitespace run. All whitespace → `''`. |
| `string_to_ascii_lowercase(text: string): string errors AllocationFailureError` | Map `A`–`Z` to `a`–`z`, preserving everything else. |
| `string_to_ascii_uppercase(text: string): string errors AllocationFailureError` | Map `a`–`z` to `A`–`Z`, preserving everything else. |
| `string_split(text: string, separator: string): string[] errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Split left to right on a nonempty literal, without overlap. A miss returns `[text]`. Preserve empty fields: `,a,` → `['', 'a', '']`. |
| `string_split_whitespace(text: string): string[] errors StringEmptyInputError, AllocationFailureError` | Return nonempty runs between whitespace sequences. `''` fails; `'   '` → `[]`. |
| `string_replace_all(text: string, search_text: string, replacement: string): string errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError` | Replace non-overlapping matches of a nonempty literal from the left. Never rescan inserted text. `string_replace_all('12-34', '-', '')` → `'1234'`. |
| `string_repeat(text: string, count: int64): string errors StringEmptyInputError, StringNegativeCountError, AllocationFailureError` | Concatenate `count` copies of nonempty text. `string_repeat(' ', 0)` → `''` (no indentation). Negative counts fail. |

### Batch 3 — Collections, binary data and file size

Array searches compare complete elements, including `''`. Byte operations inspect raw bytes, including embedded zeros, without decoding or making hex copies. `fallback_index` is returned unchanged on a miss.

| Proposed signature | Contract |
|---|---|
| `string_array_contains(values: string[], value: string): boolean` | Exact membership; false on an empty array. |
| `string_array_find_index_or(values: string[], value: string, fallback_index: int64): int64` | Zero-based index of the first equal element, or fallback. |
| `bytes_contains(buffer: Bytes, value: uint8): boolean` | True on the first occurrence of this byte; false for an empty buffer. |
| `bytes_find_index_or(buffer: Bytes, value: uint8, fallback_index: int64): int64` | First zero-based byte offset or fallback. |
| `bytes_find_last_index_or(buffer: Bytes, value: uint8, fallback_index: int64): int64` | Last zero-based byte offset or fallback. |
| `bytes_equals(left: Bytes, right: Bytes): boolean` | Equal lengths and identical contents, not handle identity. Two empty buffers compare equal. Not constant-time. |
| `bytes_starts_with(buffer: Bytes, prefix: Bytes): boolean` | Exact leading bytes. Empty prefix matches; longer prefix fails. |
| `bytes_ends_with(buffer: Bytes, suffix: Bytes): boolean` | Exact trailing bytes. Empty suffix matches; longer suffix fails. |
| `bytes_at(buffer: Bytes, index: int64): uint8 errors IndexOutOfBoundsError` | Read one byte without slicing. Negative indexes and indexes at or beyond the length fail. |
| `file_size_sync(path: FilesystemPath): int64 errors FileNotFoundError, PermissionDeniedError, MetadataUnavailableError, InvalidPathError` | Require an actual host size, following symlinks. Never synthesize zero on failure. Missing/dangling targets → `FileNotFoundError`; access denied → `PermissionDeniedError`; invalid paths (including non-directory ancestors) → `InvalidPathError`; other failures → `MetadataUnavailableError`. No content read. For non-regular files this is host metadata, not a promise about readable bytes. |

## Example Applications

- **CFC** — Use `included` above in `src/check.op`. In `src/limits.op`, replace sentinel searches for comments and forbidden path segments, the local `index_of` loop and the NUL count used only as a boolean. Check `.rs` in `parse_limit` directly, retaining positional `=` lookup. Keep `bytes_count` for counting LF bytes. Keep the actual policy buffer length check: metadata can go stale.
- **Small database** — Preserve allocation error handling. In `src/lexer.op`, recognize `_` separately from ASCII letters and digits. Lowercase the collected word once, never a quoted value. Keep numeric digit conversion where the index itself matters. In `src/persistence.op`, check `OPALDB ` and `END ` directly and validate nonempty version digits without accepting a sign. Keep the exact canonical header check and validate digits individually on the diagnostic path. Replace `has_nul` with `bytes_contains` before UTF-8 reads, dropping obsolete slice errors. Preserve malformed-input diagnostics and the stored format.
- **Other fixtures** — Prefer a helper when its contract matches the whole operation. Keep tests intended to exercise the older primitive. For instance, literal splitting is not a quoted-field parser.

```opal
import string_split, string_join from standard

let rewrite_separator = f(row: string): string errors StringEmptyInputError, StringEmptySearchTextError, AllocationFailureError =>
    let fields = propagate string_split(row, ',')
    return propagate string_join(fields, ' | ')
```

For `a,,b,` the result is `a |  | b | `, including the last empty field.

## Strengths

- Filename tests no longer need to propagate range or allocation errors.
- Explicit ASCII names keep token rules independent of locale. Unicode whitespace behavior stays consistent with existing text APIs.
- Binary checks can stop at the first match and work past embedded zeros.

## Weaknesses

- The empty-pattern distinction between boundary checks and searches needs examples.
- String-array helpers do not solve equality for arbitrary element types.
- Splitting materializes an array and all fields. A streaming parser may need a different API.

## Impact on Existing Syntax

Additive exports only. Existing `string_split_lines`, fallible last-index lookup, byte counting and range operations keep their contracts. Remove obsolete error declarations in migrated callers only when no remaining call needs them.

## Interactions with Other Concerns

Register `StringEmptyInputError` for new calls. Keep existing error-set memberships stable; callers can declare this leaf alongside existing sets. Use compiler-managed results and release partially built arrays on failure. Preserve input lifetimes across nested calls. Keep the resolver, native declarations, runtime and editor metadata consistent. CFC is also a build tool: verify the repository bootstrap with the updated compiler, not only a cached executable.

## Implementation Difficulty

Low for predicates, moderate for allocation and array ownership. After approval, track each batch in `plans/checklists/`. Start with failing, minimal test projects, make them pass, then refactor. Cover imports and exact error sets, native execution, empty and multibyte cases, overlaps, invalid counts, allocation failures and binary boundaries. Run the affected project suites and compare their output. Document every signature, error, edge case and example in `STDLIB.md`, with practical examples in the crash course and project guides. Require a separate subagent review of each batch, including tests, documentation and migrations, before moving on.

## Must NOT Have

- No `_sync` aliases for pure operations, implicit locale rules, regex interpretation or byte indexes into strings.
- No silent truncation, swallowed I/O errors or reliance on a file-size query as a guarantee about a later read.
- No change to the database grammar, persistence format or CFC policy.
