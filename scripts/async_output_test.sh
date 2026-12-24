#!/usr/bin/env bash
# Exercise the same C amalgamation that the compiler embeds.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ulimit -c 0
python3 - "$tmp/runtime.c" <<'PY'
from pathlib import Path
import json, sys
source = Path('src/compiler.rs').read_text().split('const RUNTIME_SOURCE: &str = concat!(', 1)[1].split('\n);', 1)[0]
with Path(sys.argv[1]).open('w') as out:
    for line in source.strip().splitlines():
        part = line.strip().removesuffix(',')
        if part.startswith('include_str!('):
            path = json.loads(part[len('include_str!('):-1])
            out.write((Path('src') / path).read_text())
        else:
            out.write(json.loads(part))
PY
if command -v x86_64-w64-mingw32-gcc >/dev/null; then
    echo 'checking embedded Windows runtime'
    printf '\nint main(void) { return 0; }\n' >"$tmp/entry.c"
    x86_64-w64-mingw32-gcc -std=gnu11 -I runtime "$tmp/runtime.c" "$tmp/entry.c" -lbcrypt -luserenv -lws2_32 -ladvapi32 -lntdll -o "$tmp/runtime.exe"
fi
sanitizers=(-std=gnu11 -pthread -fsanitize=address,undefined -no-pie -I runtime)
if [[ $# == 0 ]]; then
    set -- output output_partial output_cancel diagnostic transition ready registration_drop worker_signals
    # Each probe needs the runtime's private static definitions. Compile
    # the unwrapped profile once; keep the transition wrappers isolated.
    printf '#include "runtime.c"\n#include "async_output_cases.c"\n' >"$tmp/cases.c"
    cc "${sanitizers[@]}" -Werror=return-type -I tests -c "$tmp/cases.c" -o "$tmp/cases.o"
fi
for case in "$@"; do
    flags=()
    if [[ $case == transition ]]; then flags+=(-Wl,--wrap=isatty -Wl,--wrap=tcgetattr); fi
    echo "async-$case"
    if [[ -f $tmp/cases.o && $case != transition ]]; then
        printf 'int test_%s(void);\nint main(void) { return test_%s(); }\n' "$case" "$case" >"$tmp/output.c"
        flags+=("$tmp/cases.o")
    else
        printf '#include "runtime.c"\n#include "%s/tests/async_%s.c"\n' "$PWD" "$case" >"$tmp/output.c"
    fi
    cc "${sanitizers[@]}" "${flags[@]}" "$tmp/output.c" -o "$tmp/test" -ldl -lm
    timeout 12 "$tmp/test"
done
