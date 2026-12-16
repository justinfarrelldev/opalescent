#!/usr/bin/env bash
# Compare against the compiler's current sync dispatch rather than a duplicate
# formatter. Preserve even the high-bit unsigned integer compatibility cases.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
run_fixture() {
    timeout 20 "$compiler" build >/dev/null
    timeout 20 target/program
}
cd "$tmp"
cp -r "$root/test-projects/async-numeric/"{opal.toml,src} .
run_fixture >async.log
python3 - <<'PY'
from pathlib import Path
source = Path('src/main.op')
text = source.read_text().replace('import print_async from standard.async\n', '')
text = text.replace('async f(): void errors StdoutWriteErrors, ParseError', 'f(): void errors ParseError')
source.write_text(text.replace('propagate await print_async(', 'print('))
PY
run_fixture >sync.log
diff -u sync.log async.log

mkdir lines
cd lines
cp -r "$root/test-projects/async-sync-println/"{opal.toml,src} .
run_fixture >sync.log
# Guard the compatibility boundary independently: println escapes controls
# and marks long lines, whereas print(string) preserves the full payload.
python3 - <<'PY'
from pathlib import Path
from string import ascii_letters
long = (ascii_letters * 6).encode()
expected = 'first 42\n\ncafé\n'.encode() + b'a\\x0Ab\n' + long[:241] + b'...[truncated]\na\nb\n' + long + b'\n'
Path('expected.log').write_bytes(expected)
PY
diff -u expected.log sync.log
cp -r "$root/test-projects/async-println/"{opal.toml,src} .
run_fixture >async.log
diff -u sync.log async.log
