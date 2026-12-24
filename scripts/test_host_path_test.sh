#!/bin/sh
# Exercise selection without depending on a particular mount or changing
# the caller's PATH. Preserve spaces, glob characters and original ordering.
set -eu
cd "$(dirname "$0")/.."
. ./scripts/test_host_path.sh
host='/opt/local toolchain:/opt/[test]:/usr/bin:/bin'
mixed="/mnt/c/Program Files/Test:$host:/mnt/d/bin:/mnt/shared/linux:/mnt/x"
[ "$(test_host_path linux "$mixed")" = "$mixed" ]
[ "$(test_host_path 6.1-microsoft-standard-WSL2 "$mixed")" = "$host:/mnt/shared/linux" ]
[ "$(test_host_path 4.4.0-Microsoft "$host")" = "$host" ]
for unusual in '/mnt/c/bin' ":$mixed" "$mixed:" "$mixed::/bin"; do
    [ "$(test_host_path 6.1-microsoft-standard-WSL2 "$unusual")" = "$unusual" ]
done
# Model a mounted Python selected ahead of the Linux version, even on a
# non-WSL host. No file creation or writes to a host mount are required.
(
    command() {
        if [ "$2" = "$required" ]; then
            case $PATH in
                /mnt/c/*) printf '%s/%s\n' '/mnt/c/Program Files/Test' "$required" ;;
                *) if [ "$required" = python3 ]; then printf '%s\n' '/usr/bin/python3'; fi ;;
            esac
        fi
    }
    for required in python3 sleep; do
        [ "$(test_host_path 6.1-microsoft-standard-WSL2 "$mixed")" = "$mixed" ]
    done
)
printf '%s\n' 'host test PATH selection passed'
