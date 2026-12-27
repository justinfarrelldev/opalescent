#!/usr/bin/env bash
# Standalone owner, registration and real shared-library retirement tests.
set -euo pipefail
cd "$(dirname "$0")/.."
ulimit -c 0
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cc -std=gnu11 -DPROVIDER -shared -fPIC tests/async_module.c -o "$tmp/poll.so"
cp "$tmp/poll.so" "$tmp/drop.so"
flags=(-std=gnu11 -pthread -DOPAL_VIRTUAL_TEST_REPLAY -fsanitize=address,undefined -no-pie)
full=0
if (($# == 0)); then full=1; set -- module domains pool worker_call scheduler publication shutdown timers timer_cancel registrations fairness readiness tcp http_head http_body start scope join deadline barrier shield cleanup batch map each continuous group group_failure group_deadline group_stop group_scope group_acquire channel channel_wait channel_deadline channel_owner reply civil locality ranges parse byte_copy path; fi
for case in "$@"; do
    echo "async-$case"
    extra=()
    if [[ $case == domains || $case == pool ]]; then extra+=(-ffunction-sections -Wl,--gc-sections); fi
    if [[ $case == tcp ]]; then extra+=(-Wl,--wrap=opal_rc_alloc,--wrap=send,--wrap=recv,--wrap=poll,--wrap=close); fi
    if [[ $case == continuous ]]; then extra+=(-Wl,--wrap=malloc,--wrap=calloc,--wrap=realloc,--wrap=free); fi
    if [[ $case == locality || $case == byte_copy || $case == channel_owner ]]; then extra+=(runtime/opal_rc.c -ffunction-sections -Wl,--gc-sections); fi
    if [[ $case == channel_owner ]]; then extra+=(runtime/opal_string.c -Wl,--wrap=opal_rc_alloc,--wrap=malloc,--wrap=opal_string_release); fi
    if [[ $case == ranges ]]; then extra+=(runtime/opal_rc.c -ffunction-sections -fno-builtin-memset -Wl,--gc-sections,--wrap=memset,--wrap=calloc); fi
    if [[ $case == civil ]]; then extra+=(runtime/opal_runtime.c -Wl,--wrap=time); fi
    if [[ $case == worker_call || $case == module || $case == cleanup || $case == path || $case == tcp ]]; then extra+=(runtime/opal_rc.c runtime/opal_string.c -ffunction-sections -Wl,--gc-sections); fi
    # Amortize instrumentation only for the full, uniform scheduler profile.
    # Explicit selections and probes with custom linkage compile standalone.
    bundle=''
    if ((full && !${#extra[@]})); then
        case "$case" in
            group|group_acquire|group_failure|group_scope|channel|channel_deadline|registrations|timers|timer_cancel|scope) bundle=scheduler ;;
            group_deadline|group_stop|join|channel_wait|reply) bundle=wait ;;
            scheduler|start|deadline|barrier|shield|each) bundle=admission ;;
        esac
    fi
    source=("tests/async_$case.c")
    if [[ -n $bundle ]]; then
        object="$tmp/$bundle.o"
        if [[ ! -f $object ]]; then
            cc "${flags[@]}" -Werror=return-type -c "tests/async_${bundle}_cases.c" -o "$object"
        fi
        printf 'int test_%s(void); int main(void) { return test_%s(); }\n' "$case" "$case" >"$tmp/entry.c"
        source=("$tmp/entry.c" "$object")
    fi
    cc "${flags[@]}" "${source[@]}" "${extra[@]}" -o "$tmp/test" -ldl -lm
    timeout 15 "$tmp/test" "$tmp/poll.so" "$tmp/drop.so"
    if [[ $case == worker_call ]]; then
        status=0
        timeout 5 "$tmp/test" oversize 2>"$tmp/oversize" || status=$?
        [[ $status == 1 ]] && printf '%s\n' 'worker input exceeds transfer allocation limit (64 MiB); partition the arguments' |
            cmp - "$tmp/oversize" || { head -30 "$tmp/oversize"; exit 1; }
    fi
    if [[ $case == parse && -f /usr/share/i18n/charmaps/UTF-8.gz ]] && command -v localedef >/dev/null; then
        # Private locales exercise both comma and multibyte radix strings.
        for language in de_DE ps_AF; do
            [[ -f /usr/share/i18n/locales/$language ]] || continue
            localedef --no-archive -i "$language" -f UTF-8 "$tmp/$language.UTF-8"
            LOCPATH="$tmp" timeout 15 "$tmp/test" "$language.UTF-8"
        done
    fi
done
