#!/usr/bin/env bash
# Explicit real loopback gate. Test-only wrappers never enter ordinary builds.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
for project in "$root/test-projects/"{async-tcp*,small-database-mutations,small-database-extended}; do
    if compgen -G "$project/*.py" >/dev/null; then
        echo "unexpected host script inside $project" >&2
        exit 1
    fi
done
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export OPAL_REAL_CC=$(command -v cc) OPAL_TCP_TESTS="$root/tests"
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1:exitcode=86 LSAN_OPTIONS=exitcode=86 UBSAN_OPTIONS=halt_on_error=1:exitcode=86
cd "$tmp"
cp -r "$root/test-projects/async-tcp-accept/"{opal.toml,src} .
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n" "$arg" "$OPAL_TCP_TESTS/async_rc_audit.c" >audit.c' \
    '    if [[ ${CHECK_ACCEPT:-} == 1 ]]; then' \
    '      printf "#include \"%s\"\n" "$OPAL_TCP_TESTS/async_tcp_accept.c" >>audit.c' \
    '      args+=(-Wl,--wrap=opal_async_child_cancelled,--wrap=__opal_using_cleanup_tcp_close)' \
    '    elif [[ ${CHECK_DATABASE:-} == 1 ]]; then' \
    '      printf "#include \"%s\"\n" "$OPAL_TCP_TESTS/async_tcp_database.c" >>audit.c' \
    '      args+=(-Wl,--wrap=send,--wrap=recv,--wrap=connect,--wrap=close,--wrap=accept4,--wrap=accept)' \
    '    elif [[ ${CHECK_DRAIN:-} == 1 ]]; then' \
    '      printf "#include \"%s\"\n" "$OPAL_TCP_TESTS/async_database_drain.c" >>audit.c' \
    '      args+=(-Wl,--wrap=rename,--wrap=accept,--wrap=accept4,--wrap=opal_std_channel_finish)' \
    '    elif [[ ${CHECK_MUTATIONS:-} == 1 ]]; then' \
    '      printf "#include \"%s\"\n" "$OPAL_TCP_TESTS/async_tcp_mutations.c" >>audit.c' \
    '      args+=(-Wl,--wrap=send,--wrap=recv,--wrap=opal_std_bytes_decode_utf8_chunked)' \
    '    fi' \
    '    arg=audit.c' \
    '  fi' \
    '  args+=("$arg")' \
    'done' \
    'exec "$OPAL_REAL_CC" -no-pie -fsanitize=address,undefined -fno-omit-frame-pointer "${args[@]}"' >cc
chmod +x cc
CHECK_ACCEPT=1 PATH="$tmp:$PATH" timeout 30 "$compiler" build
for edge in 0 1 2 3; do
    FIXTURE_CANCEL_ACCEPT=$edge timeout 25 python3 "$root/tests/async_tcp_accept.py" --audit "$edge" 2>log || { head -60 log; exit 1; }
    awk '/^TCP owners balanced$/{peer++} /^async RC audit passed$/{rc++} END{exit !(peer==1 && rc==1)}' log || { head -60 log; exit 1; }
    echo "TCP accept: balanced at cancellation edge $edge"
done
mkdir echo
cd echo
cp -r "$root/test-projects/async-tcp-echo/"{opal.toml,src} .
CHECK_ACCEPT=0 PATH="$tmp:$PATH" timeout 30 "$compiler" build
timeout 25 python3 "$root/tests/async_tcp_echo.py" 2>log || { head -60 log; exit 1; }
awk '/^async RC audit passed$/{rc++} END{exit rc!=1}' log || { head -60 log; exit 1; }
echo 'TCP echo: balanced borrowed and temporary buffers'
mkdir "$tmp/frames"
cd "$tmp/frames"
cp -r "$root/test-projects/async-tcp/"{opal.toml,src} .
PATH="$tmp:$PATH" timeout 30 "$compiler" build
timeout 30 python3 "$root/scripts/async_tcp_frames.py" --audit
mkdir "$tmp/each"
cd "$tmp/each"
cp -r "$root/test-projects/async-tcp-each/"{opal.toml,src} .
PATH="$tmp:$PATH" timeout 30 "$compiler" build
timeout 25 python3 "$root/tests/async_tcp_each.py" --audit
cp "$root/test-projects/async-tcp-each/host/main.op" src/main.op
PATH="$tmp:$PATH" timeout 30 "$compiler" build
timeout 20 python3 "$root/tests/async_tcp_stop.py"
mkdir "$tmp/http"
cd "$tmp/http"
cp -r "$root/test-projects/async-http-server/"{opal.toml,src} .
PATH="$tmp:$PATH" timeout 30 "$compiler" build
timeout 20 python3 "$root/tests/async_http_server.py" --audit
mkdir "$tmp/mutations"
cd "$tmp/mutations"
cp -r "$root/test-projects/small-database-mutations/"{opal.toml,src} .
CHECK_ACCEPT=0 CHECK_MUTATIONS=1 PATH="$tmp:$PATH" timeout 30 "$compiler" build
timeout 30 python3 "$root/tests/async_tcp_mutations.py" --audit 2>log || { head -60 log; exit 1; }
awk '/^mutation transport audit passed$/{db++} /^async RC audit passed$/{rc++} END{exit !(db==1 && rc==1)}' log || { head -60 log; exit 1; }
echo 'TCP mutations: partial reply, whole-frame expiry and shutdown balanced'
mkdir "$tmp/database"
cd "$tmp/database"
project="$root/test-projects/small-database-extended"
cp -r "$project/"{opal.toml,src} .
cp "$project/host/tcp/main.op" src/main.op
CHECK_DATABASE=1 PATH="$tmp:$PATH" timeout 35 "$compiler" build
timeout 35 python3 -B "$root/tests/async_tcp_database.py" --audit
mkdir "$tmp/service"
cd "$tmp/service"
cp -r "$project/"{opal.toml,src} .
CHECK_DRAIN=1 PATH="$tmp:$PATH" timeout 35 "$compiler" build
timeout 30 python3 -B "$root/tests/async_database_service.py" --audit
timeout 15 python3 -B "$root/tests/async_database_drain.py"
timeout 30 python3 "$root/scripts/async_database_client.py" "$PWD/target/program" --audit
timeout 30 python3 "$root/scripts/async_database_input.py" "$PWD/target/program" --audit
# Native workers stay offline even for integration cases. Exercise both
# production clients against their own servers in a separate executable.
cp "$project/host/loopback/main.op" src/main.op
PATH="$tmp:$PATH" timeout 35 "$compiler" build
NO_PROXY=127.0.0.1 no_proxy=127.0.0.1 timeout 20 ./target/program >out 2>log || { head -60 log; exit 1; }
printf '200 200 200 400 200 1 200 1 1\n' | cmp - out
printf 'async RC audit passed\n' | cmp - log
echo 'Database: concurrent Opalescent clients and HTTP/TCP result parity passed'
mkdir -p "$tmp/repl/tests"
cd "$tmp/repl"
cp -r "$project/"{opal.toml,src} .
cp "$project/host/repl.test.op" tests/
timeout 40 "$compiler" test --root "$PWD" --kind end_to_end >log 2>&1 || { head -40 log; exit 1; }
awk '/^6 passed, 0 flaky, 0 failed/ {ok=1} END {exit !ok}' log
echo 'Database: six end-to-end PTY cases passed'
