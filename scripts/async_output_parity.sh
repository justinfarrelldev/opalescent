#!/usr/bin/env bash
# Compare against the compiler's current sync dispatch rather than a duplicate
# formatter. Preserve even the high-bit unsigned integer compatibility cases.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
cp -r "$root/test-projects/async-numeric/"{opal.toml,src} .
timeout 20 "$compiler" run >async.log
python3 - <<'PY'
from pathlib import Path
source = Path('src/main.op')
text = source.read_text().replace('import print_async from standard.async\n', '')
text = text.replace('async f(): void errors StdoutWriteErrors, ParseError', 'f(): void errors ParseError')
source.write_text(text.replace('propagate await print_async(', 'print('))
PY
timeout 20 "$compiler" run >sync.log
diff -u sync.log async.log
