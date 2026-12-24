# Sourced only by test drivers. On WSL the Linux linker's tool search can
# issue hundreds of cross-filesystem metadata requests per tiny executable.
# Keep the original environment for production builds and non-WSL hosts.
test_host_path() (
    original=$2
    case $1 in
        *microsoft*|*Microsoft*) ;;
        *) printf '%s\n' "$original"; return ;;
    esac
    # Empty components mean the current directory; never reinterpret them.
    case :$original: in *::*) printf '%s\n' "$original"; return ;; esac
    candidate=
    rest=$original:
    while [ -n "$rest" ]; do
        part=${rest%%:*}
        rest=${rest#*:}
        case $part in
            /mnt/[a-zA-Z]|/mnt/[a-zA-Z]/*) continue ;;
        esac
        candidate=${candidate:+$candidate:}$part
    done
    if [ -z "$candidate" ] || [ "$candidate" = "$original" ]; then
        printf '%s\n' "$original"
        return
    fi
    # A mounted custom toolchain must not silently turn into a different
    # compiler. Resolve in subshells so shell command caches cannot leak.
    for tool in cargo rustc cc gcc clang as ld ar nm llvm-config \
            x86_64-w64-mingw32-gcc x86_64-w64-mingw32-objdump wine \
            python3 sh bash which ls timeout awk realpath mktemp diff cmp \
            sleep dirname uname head tail mkdir rm cp mv chmod ln tee cat \
            env tr sort cut wc date sed readlink objdump readelf file; do
        before=$(PATH=$original; command -v "$tool" || :)
        after=$(PATH=$candidate; command -v "$tool" || :)
        if [ "$before" != "$after" ]; then printf '%s\n' "$original"; return; fi
    done
    printf '%s\n' "$candidate"
)

use_test_host_path() {
    PATH=$(test_host_path "$(uname -r)" "$PATH") || return 1
    export PATH
}
