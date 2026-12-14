#!/usr/bin/env bash
# Bootstrap the repository's own line checker; no global opalescent or cfc needed.
set -euo pipefail
unset CDPATH
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$PWD
project=test-projects/cfc
cache=target/tools

# Build for the host even if Cargo is configured for cross-compilation. Omit
# debug symbols from this tool compiler to keep its content hash inexpensive.
host=$(rustc --print host-tuple)
CARGO_PROFILE_DEV_DEBUG=0 cargo build --quiet --locked --bin opalescent \
    --target "$host" --target-dir "$root/target" >&2
compiler="$root/target/$host/debug/opalescent"

# Include paths and contents so replacements, renames and deletions count.
# cfc.limits is deliberately not a build input: cfc reads it on every run.
shopt -s globstar
inputs=("$compiler" "$project/opal.toml" "$project"/src/**/*.op)
key=$({ printf '%s\0' "${inputs[@]}"; git hash-object --no-filters "${inputs[@]}"; } | git hash-object --stdin)
checker="$cache/cfc-$key"

# Build privately, then publish a complete binary for this exact input key.
# Parallel callers never depend on a separate timestamp or metadata file.
build_checker() (
    echo 'Building repository line checker (cfc)...' >&2
    mkdir -p "$cache"
    build=$(mktemp -d "$cache/build.XXXXXXXX")
    trap 'rm -rf "$build"' EXIT
    cp -R "$project/opal.toml" "$project/src" "$build/"
    (cd "$build" && "$compiler" build) >&2
    if [[ ! -x $build/target/program ]]; then
        echo 'cfc build produced no executable' >&2
        exit 2
    fi
    mv -f "$build/target/program" "$checker"
)

if [[ ! -x $checker ]]; then
    build_checker
fi
exec "$checker"
