# cfc — Rust file line-count checker

Run `cfc` from the root of a Rust project. It checks files under the **current working directory** and reads only `./cfc.limits`, never a config beside the executable or in a parent directory. It doesn't need a Git checkout, Cargo, a shell script, or an Opalescent installation at run time.

## Build, test and install

From the Opalescent repository root, with the [compiler prerequisites](../../README.md#requirements) installed, rebuild the compiler so it includes the regular-file predicate fix. The executable-level test uses a POSIX pseudo-terminal.

```sh
cargo build --release
cd test-projects/cfc
../../target/release/opalescent test --root .
../../target/release/opalescent build
mkdir -p "$HOME/.local/bin"
install -m 755 target/program "$HOME/.local/bin/cfc"
```

If necessary, add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile. Then change to a project and run `cfc` with no arguments. The compiler calls its output `target/program`; the install command names it `cfc`.

## Project limits

Without a config, the limit is **1,000 lines per file**. To change it, put a UTF-8 file named `cfc.limits` in the directory where you run `cfc`:

```text
# A lower default and two exceptions
default = 800
src/main.rs = 1200
src/generated bindings.rs = 2000
```

- The policy must be a regular file of at most 32 KiB, without NUL bytes. Use one `key = number` per line. Blank lines and whole-line `#` comments are ignored. Whitespace around the key and number is optional.
- Use exact, case-sensitive, project-relative `.rs` paths with `/` separators and no leading `./`. No globbing or quoting. Names containing `=` are not supported.
- Limits are nonnegative signed 64-bit integers. Zero allows no newline characters. A file exactly at the limit passes. Duplicate keys and malformed entries fail the check.
- `default` is optional. File overrides win regardless of order. See [this repository's limits](../../cfc.limits) for the policy from [the Bash checker](../../scripts/check-line-count.sh).

[Policy parsing](src/limits.op) checks the bytes actually read with `bytes_contains` before decoding text. `string_array_contains` catches duplicates and `string_array_find_index_or` finds an override by exact filename.

## What gets checked

[The filename filter](src/check.op) uses `string_starts_with` and `string_ends_with` so even short filenames need no slicing or special length checks.

The scan includes `.rs` files even in `tests/`, except files named `tests.rs`, `test_*.rs`, or `*_test.rs`. It skips the top-level `target/` and `.git/`. It skips non-regular files such as named pipes and does not descend into directory symlinks. Links to regular files are checked by their link name.

Like `wc -l`, the checker counts LF characters: CRLF counts once and an unterminated final line doesn't count. It reads each source once as raw bytes, including embedded NULs and non-UTF-8 data. Allow memory for the largest file. It prints per-file counts, the total checked and a list of violations.

| Exit | Meaning |
| --- | --- |
| 0 | All files passed, or no matching files were found. |
| 1 | At least one file exceeded its limit. |
| 2 | Configuration or scan error; the check could not finish. |
