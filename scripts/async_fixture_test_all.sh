#!/usr/bin/env bash
# Give repeated checked-image links in the default Rust suite a private PIC
# runtime object store. Do not change application, standalone C or Cargo links.
set -euo pipefail
cd "$(dirname "$0")/.."

with_reload_objects() (
    cc=$(command -v cc || :)
    driver=$(realpath "$cc" 2>/dev/null || :)
    if [[ $(uname -s) != Linux || $cc != /usr/bin/cc || ! $driver =~ ^/usr/bin/([a-zA-Z0-9_-]+-)?gcc-[0-9]+$ ]] \
        || ! command -v python3 >/dev/null; then
        "$@"
        return
    fi
    # With custom compiler search settings, keep the original single command.
    if [[ -v GCC_EXEC_PREFIX || -v COMPILER_PATH || -v GCC_SPECS || -v LD_PRELOAD ]]; then
        "$@"
        return
    fi
    scratch=$(mktemp -d)
    trap 'rm -rf "$scratch"' EXIT
    mkdir "$scratch/objects"
    export OPAL_FIXTURE_CC="$cc" OPAL_FIXTURE_OBJECTS="$scratch/objects"
    export OPAL_FIXTURE_LINK="$PWD/scripts/async_fixture_link.py"
    unset OPAL_FIXTURE_BUILD OPAL_FIXTURE_TOOLCHAIN OPAL_FIXTURE_STAGE OPAL_FIXTURE_GOLD
    printf '%s\n' '#!/bin/sh' \
        'if [ "$1" = -shared ]; then exec python3 -BS "$OPAL_FIXTURE_LINK" "$@"; fi' \
        'exec "$OPAL_FIXTURE_CC" "$@"' > "$scratch/cc"
    chmod +x "$scratch/cc"
    PATH="$scratch:$PATH" "$@"
)

export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-1}
with_reload_objects cargo test -j "$CARGO_BUILD_JOBS" -- --test-threads=1
