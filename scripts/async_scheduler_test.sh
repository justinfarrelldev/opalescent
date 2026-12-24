#!/usr/bin/env bash
# Standalone owner, registration and real shared-library retirement tests.
set -euo pipefail
cd "$(dirname "$0")/.."
ulimit -c 0
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cc -std=gnu11 -DPROVIDER -shared -fPIC tests/async_module.c -o "$tmp/poll.so"
cp "$tmp/poll.so" "$tmp/drop.so"
if (($# == 0)); then set -- module scheduler timers timer_cancel registrations fairness start scope join deadline barrier shield cleanup batch map each continuous group group_failure group_deadline group_stop group_scope group_acquire channel channel_wait channel_deadline channel_owner reply civil locality ranges parse byte_copy path; fi
for case in "$@"; do
    echo "async-$case"
    extra=()
    if [[ $case == continuous ]]; then extra+=(-Wl,--wrap=malloc,--wrap=calloc,--wrap=realloc,--wrap=free); fi
    if [[ $case == locality || $case == byte_copy || $case == channel_owner ]]; then extra+=(runtime/opal_rc.c -ffunction-sections -Wl,--gc-sections); fi
    if [[ $case == channel_owner ]]; then extra+=(runtime/opal_string.c -Wl,--wrap=opal_rc_alloc,--wrap=malloc,--wrap=opal_string_release); fi
    if [[ $case == ranges ]]; then extra+=(runtime/opal_rc.c -ffunction-sections -fno-builtin-memset -Wl,--gc-sections,--wrap=memset,--wrap=calloc); fi
    if [[ $case == civil ]]; then extra+=(runtime/opal_runtime.c -Wl,--wrap=time); fi
    if [[ $case == module || $case == cleanup || $case == path ]]; then extra+=(runtime/opal_rc.c runtime/opal_string.c -ffunction-sections -Wl,--gc-sections); fi
    cc -std=gnu11 -pthread -DOPAL_VIRTUAL_TEST_REPLAY -fsanitize=address,undefined -no-pie "tests/async_$case.c" "${extra[@]}" -o "$tmp/test" -ldl -lm
    timeout 15 "$tmp/test" "$tmp/poll.so" "$tmp/drop.so"
    if [[ $case == parse && -f /usr/share/i18n/charmaps/UTF-8.gz ]] && command -v localedef >/dev/null; then
        # Private locales exercise both comma and multibyte radix strings.
        for language in de_DE ps_AF; do
            [[ -f /usr/share/i18n/locales/$language ]] || continue
            localedef --no-archive -i "$language" -f UTF-8 "$tmp/$language.UTF-8"
            LOCPATH="$tmp" timeout 15 "$tmp/test" "$language.UTF-8"
        done
    fi
done
