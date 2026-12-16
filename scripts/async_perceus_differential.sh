#!/usr/bin/env bash
# Keep one source of truth: perturb the repository's real synchronous Perceus
# regressions in scratch projects. An await before each top-level statement
# must not release a parent, hide a weak observer, or donate a live share.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [[ $# == 0 ]]; then
    set -- weak-child late-observer observable-fallback donor-choice record-reuse array-reuse owned-products callbacks \
        append-observer append-projection array-assignment borrowed-args call-operand-lifetime donor-extent \
        functional-append guard-array iterator-owners owned-array-parameters receiver-effects shadowed-owners \
        shared-retirement large-variant managed-filter owned-sums sum-reuse
fi
for case in "$@"; do
    mkdir "$tmp/$case"
    cd "$tmp/$case"
    cp -r "$root/test-projects/perceus-$case/"{src,opal.toml} .
    timeout 20 "$compiler" run >reference
    python3 - <<'PY'
from pathlib import Path
source = Path('src/main.op')
header = 'entry main = f(): void errors IndexOutOfBoundsError =>'
before, body = source.read_text().split(header)
assert 'print(' not in before
new = ['import yield_now, print_async from standard.async',
       'import type StdoutWriteErrors from standard.errors', before.rstrip(),
       'entry main = async f(): void errors IndexOutOfBoundsError, StdoutWriteErrors =>']
for line in body.splitlines():
    if line.startswith(('    let ', '    guard ', '    print(', '    if ', '    return void')):
        new.append('    await yield_now()')
    new.append(line.replace('print(', 'propagate await print_async('))
assert new.count('    await yield_now()') >= 3
source.write_text('\n'.join(new)+'\n')
PY
    timeout 20 "$compiler" run >suspended
    diff -u reference suspended
    echo "perceus-$case: matching synchronous and suspended traces"
done
