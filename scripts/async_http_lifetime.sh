#!/usr/bin/env bash
# Count backend references at application exit, including initialization failure.
set -euo pipefail
ulimit -c 0
root=$(cd "$(dirname "$0")/.." && pwd)
compiler=${OPAL_COMPILER:-$root/target/debug/opalescent}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -r "$root/test-projects/async-http/"{opal.toml,src} "$tmp/"
export OPAL_TEST_ROOT="$root"
export REAL_CC=$(command -v cc) FIXTURE="$root/tests/async_http_lifetime.c" AUDIT="$root/tests/async_rc_audit.c"
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' 'args=()' \
    'for arg in "$@"; do' \
    '  if [[ $arg == */opal_runtime.c ]]; then' \
    '    printf "#include \"%s\"\n#include \"%s\"\n#include \"%s\"\n" "$arg" "$FIXTURE" "$AUDIT" >transport.c' \
    '    arg=transport.c' \
    '    args+=(-no-pie -fsanitize=address,undefined -Wl,--wrap=dlopen,--wrap=dlsym,--wrap=dlclose,--wrap=posix_spawn,--wrap=calloc,--wrap=free)' \
    '  fi' \
    '  args+=("$arg")' \
    'done' 'exec "$REAL_CC" "${args[@]}"' >"$tmp/cc"
chmod +x "$tmp/cc"
cd "$tmp"
PATH="$tmp:$PATH" timeout 30 "$compiler" build
mkdir download
cp -r "$root/test-projects/async-download/"{opal.toml,src} download/
(cd download && PATH="$tmp:$PATH" timeout 30 "$compiler" build)
mkdir ordinary
cp -r "$root/test-projects/async-http/"{opal.toml,src} ordinary/
(cd ordinary && timeout 30 "$compiler" build)
export NO_PROXY='127.0.0.1,localhost,::1' no_proxy='127.0.0.1,localhost,::1'
export ASAN_OPTIONS=detect_leaks=1:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1
python3 - <<'PY'
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import gzip, os, queue, socket, ssl, subprocess, threading
from pathlib import Path

disconnected = queue.Queue()
expected_eof = [0, 1, 2, 6, 6, 6, 6, 7]
uploads = []
interrupted = threading.Event()
gzip_input = bytes(range(256)) * 256
gzip_wire = gzip.compress(gzip_input)
class Handler(BaseHTTPRequestHandler):
    def upload(self):
        data = self.rfile.read(int(self.headers['Content-Length']))
        uploads.append((self.command, data))
        if self.path == '/interrupt':
            self.connection.settimeout(4)
            assert not self.connection.recv(1)
            interrupted.set()
            return
        self.send_response(201)
        self.send_header('Content-Length', '5')
        self.end_headers()
        self.wfile.write(b'saved')

    do_POST = do_PUT = do_PATCH = upload

    def do_GET(self):
        if self.path == '/tls-downgrade':
            assert isinstance(self.connection, ssl.SSLSocket)
            self.send_response(302)
            self.send_header('Location', f'http://127.0.0.1:{server.server_port}/tls-forbidden')
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        if self.path == '/download-redirect':
            gate.settimeout(4)
            assert gate.recv(1) == b'R'
            self.send_response(302)
            self.send_header('Location', 'file:///not-http')
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        if self.path.startswith('/download-gzip/'):
            body = gzip.compress(b'') if self.path.endswith('/truncated-empty') else gzip_wire
            if self.path.endswith(('/truncated', '/truncated-empty')):
                body = body[:-4]
            self.send_response(200)
            self.send_header('Content-Encoding', 'gzip')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if self.path.startswith('/download/'):
            mode = int(self.path.rsplit('/', 1)[1])
            if mode == 6:
                gate.settimeout(4)
                assert gate.recv(1) == b'H'
            self.send_response(404 if not mode else 200)
            self.send_header('Content-Length', str((5, 5, 5, 5, 0, 2097152, 5, 5, 3)[mode]))
            self.end_headers()
            if mode in (2, 3, 8):
                self.wfile.write(bytes(range(3)))
            if mode in expected_eof:
                self.connection.settimeout(4)
                assert not self.connection.recv(1)
                disconnected.put(mode)
            if mode == 5:
                self.wfile.write(bytes(range(256)) * 8192)
            return
        if self.path == '/parked':
            overlap.wait(3)
            self.connection.settimeout(4)
            assert not self.connection.recv(1)
            joined.append(self.client_address)
            return
        if self.path in inspections:
            status, body = inspections[self.path]
            self.send_response(status)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        assert self.path == '/parallel'
        arrivals.wait(4)
        self.send_response(200)
        self.send_header('Content-Length', '0')
        self.end_headers()

inspections = {'/rain': (299, b'Rain'), '/missing': (300, b'\xff'),
               '/utf8': (200, ('a' * 31 + '☀️').encode()), '/nul': (200, b'x\x00y'),
               '/again': (200, b'\x00' + b'x' * 63 + b'\xff')}
arrivals = threading.Barrier(4)
overlap = threading.Barrier(2)
joined = []
with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        args = ['target/program', f'http://127.0.0.1:{server.server_port}', 'parallel']
        scripted = ['target/program', 'http://127.0.0.1:1/script/start', 'dns']
        script_env = dict(os.environ, CHECK_HTTP_SCRIPT='1')
        uninstrumented = subprocess.run(['ordinary/target/program', args[1] + '/rain', 'dns'],
                                        env=dict(script_env, CHECK_HTTP_CA='/unused.pem', CHECK_DOWNLOAD_WINDOW='1'),
                                        capture_output=True, check=True, timeout=5)
        assert (uninstrumented.stdout, uninstrumented.stderr) == (b'299\n', b''), uninstrumented
        replay = subprocess.run(scripted, env=script_env, capture_output=True, check=True, timeout=5)
        assert replay.stdout == b'200\n' and b'scripted HTTP redirects consumed in order' in replay.stderr, replay
        wrong = subprocess.run([scripted[0], scripted[1] + '-wrong', scripted[2]], env=script_env,
                               capture_output=True, timeout=5)
        assert wrong.returncode != 0 and b'scripted.uri' in wrong.stderr, wrong
        unmet = subprocess.run(scripted, env=dict(script_env, CHECK_HTTP_SCRIPT='unmet'),
                               capture_output=True, timeout=5)
        assert unmet.returncode != 0 and b'scripted_hops == 2' in unmet.stderr, unmet
        key, cert = Path('test.key').resolve(), Path('test.pem').resolve()
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-subj', '/CN=127.0.0.1', '-addext', 'subjectAltName=IP:127.0.0.1',
                        '-keyout', key, '-out', cert], check=True, timeout=15, stderr=subprocess.PIPE,
                       env=dict(os.environ, OPENSSL_CONF='/dev/null'))
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert, key)
        for address in ('127.0.0.1', '127.0.0.2'):
            with ThreadingHTTPServer((address, 0), Handler) as secure:
                secure.socket = tls.wrap_socket(secure.socket, server_side=True)
                tls_thread = threading.Thread(target=secure.serve_forever, daemon=True)
                tls_thread.start()
                try:
                    uri = f'https://{address}:{secure.server_port}'
                    tls_env = dict(os.environ, CHECK_HTTP_CA=str(cert), NO_PROXY=address, no_proxy=address)
                    if address == '127.0.0.1':
                        secure_get = subprocess.check_output([args[0], uri + '/rain', 'dns'], env=tls_env, timeout=5)
                        downgrade = subprocess.check_output([args[0], uri + '/tls-downgrade', 'dns'],
                                                            env=tls_env, timeout=5)
                        assert (secure_get, downgrade) == (b'299\n', b'HttpRedirectError\n'), (secure_get, downgrade)
                    else:
                        mismatch = subprocess.check_output([args[0], uri + '/rain', 'dns'], env=tls_env, timeout=5)
                        assert mismatch == b'HttpTlsError\n', mismatch
                finally:
                    secure.shutdown()
                    tls_thread.join()
        for env, expected in [(os.environ, b'joined\n'), (dict(os.environ, FIXTURE_REJECT='1'), b'HttpConnectionError\n')]:
            assert subprocess.check_output(args, timeout=10, env=env) == expected
        destination = Path('result.bin')
        for mode, expected, content in [
            (0, b'HttpStatusError', b'untouched'),
            (2, b'received 3', bytes(range(3))),
            (3, b'HttpProtocolError', bytes(range(3))),
            (4, b'received 0', b''),
            (5, b'received 2097152', bytes(range(256)) * 8192),
        ]:
            destination.write_bytes(b'untouched')
            command = ['download/target/program', f'{args[1]}/download/{mode}', str(destination)]
            if mode == 2:
                command.append('first-only')
            transfer = subprocess.run(command, capture_output=True, timeout=12)
            assert transfer.returncode == 0 and transfer.stdout == expected + b'\n', transfer
            assert b'async RC audit passed' in transfer.stderr and destination.read_bytes() == content, transfer
            if mode in (0, 2):
                assert disconnected.get(timeout=2) == mode
        for mode in ('complete', 'first-only', 'truncated'):
            command = ['download/target/program', f'{args[1]}/download-gzip/{mode}', str(destination)]
            if mode == 'first-only':
                command.append(mode)
            transfer = subprocess.run(command, capture_output=True, check=True, timeout=10)
            written = destination.read_bytes()
            assert b'async RC audit passed' in transfer.stderr, transfer
            if mode == 'first-only':
                assert 0 < len(written) <= 16384 and written == gzip_input[:len(written)], transfer
                assert transfer.stdout == f'received {len(written)}\n'.encode(), transfer
            else:
                assert written == gzip_input, transfer
                expected = b'HttpProtocolError\n' if mode == 'truncated' else b'received 65536\n'
                assert transfer.stdout == expected, transfer
        gate, sender = socket.socketpair()
        with gate, sender:
            tasks = subprocess.run(args, timeout=24, capture_output=True, pass_fds=(sender.fileno(),),
                                   env=dict(os.environ, CHECK_DOWNLOAD_TASKS=args[1], DOWNLOAD_GATE=str(sender.fileno())))
        assert not tasks.returncode and b'six downloads released a single lane' in tasks.stderr, tasks
        assert b'stream cancellation retained published redirect and gzip failures once' in tasks.stderr, tasks
        assert b'consumer delay excluded from network timeout' in tasks.stderr, tasks
        assert sorted(disconnected.get(timeout=2) for _ in expected_eof) == expected_eof
        print(tasks.stderr.decode(), end='')
        sent = subprocess.check_output([*args[:2], 'uploads'], timeout=10)
        assert sent == b'saved\n' and uploads == [('POST', 'café 7'.encode()), ('PUT', b'\x00\xff\x00A'), ('PATCH', b'')]
        uploads.clear()
        bounded = subprocess.check_output([*args[:2], 'upload-limit'], timeout=10)
        assert bounded == b'201\n' and uploads == [('POST', 'é'.encode() * 524288)], bounded
        uploads.clear()
        recovered = subprocess.run([*args[:2], 'interrupt'], timeout=10, check=True, capture_output=True,
                                   env=dict(os.environ, FIXTURE_INTERRUPT='1'))
        # The follow-up barrier requires all four lanes: even one leaked
        # reservation or worker packet would prevent its completion.
        assert recovered.stdout == b'joined\n' and interrupted.wait(2), recovered
        assert b'async RC audit passed' in recovered.stderr, recovered.stderr
        assert uploads == [('POST', b'exactly once')], uploads
        assert recovered.stderr.count(b'cancelled private upload prefix') == 1, recovered.stderr
        print(recovered.stderr.decode(), end='')
        status = subprocess.run([*args[:2], 'stream-status'], timeout=10, capture_output=True)
        assert status.returncode == 0 and status.stdout == b'ok\nHttpStatusError\nok\nHttpStatusError\nok\n', status
        assert b'async RC audit passed' in status.stderr, status
        probe = subprocess.run([*args[:2], 'inspect'], timeout=10, capture_output=True,
                               env=dict(os.environ, CHECK_DOWNLOAD_WINDOW='1'))
        assert not probe.returncode and b'HTTP pull window and abandoned callback balanced' in probe.stderr, probe
        inspected = probe.stdout
        assert inspected == ('Rain\nHttpStatusError\n' + 'a' * 31 + '☀️\nEmbeddedNulError\nInvalidUtf8Error\n').encode(), inspected
        failures = []
        for fault in ('FIXTURE_BACKEND_OOM', 'FIXTURE_URL_OOM', 'FIXTURE_OPTION_OOM'):
            outcome = subprocess.check_output([args[0], args[1], 'dns'], timeout=5, env={**os.environ, fault: '1'})
            if outcome != b'AllocationFailureError\n':
                failures.append((fault, outcome))
        if socket.has_ipv6:
            class LocalV6(ThreadingHTTPServer):
                address_family = socket.AF_INET6
            with LocalV6(('::1', 0), Handler) as ipv6:
                serving = threading.Thread(target=ipv6.serve_forever, daemon=True)
                serving.start()
                try:
                    outcome = subprocess.check_output([args[0], f'http://[::1]:{ipv6.server_port}', 'parallel'], timeout=8)
                    if outcome != b'joined\n':
                        failures.append(('IPv6', outcome))
                finally:
                    ipv6.shutdown()
                    serving.join()
        args[1] = f'http://localhost:{server.server_port}'
        assert subprocess.check_output(args, timeout=10, env=dict(os.environ, FIXTURE_NAME='1')) == b'joined\n'
        outcome = subprocess.check_output(args, timeout=10, env=dict(os.environ, FIXTURE_NAME='1', FIXTURE_MULTIPLE='1'))
        if outcome != b'joined\n':
            failures.append(('address fallback', outcome))
        proxy_env = dict(os.environ, FIXTURE_PROXY='1', FIXTURE_NAME='1',
                         http_proxy='http://127.0.0.1:1', NO_PROXY='weather.invalid', no_proxy='weather.invalid')
        outcome = subprocess.check_output([args[0], f'http://weather.invalid:{server.server_port}', 'parallel'],
                                          timeout=8, env=proxy_env)
        if outcome != b'joined\n':
            failures.append(('proxy exclusion', outcome))
        args[2] = 'dns'
        ignored = subprocess.run(['/usr/bin/env', '--ignore-signal=CHLD', *args], stdout=subprocess.PIPE, timeout=5)
        if ignored.returncode or ignored.stdout != b'HttpResolutionError\n':
            failures.append(('inherited SIGCHLD', ignored.returncode, ignored.stdout))
        assert not failures, failures
        assert subprocess.check_output(args, timeout=3, env=dict(os.environ, FIXTURE_STALL='1')) == b'TimeoutError\n'
        subprocess.run(['cargo', 'test', '--locked', '--offline', '--lib', 'checked_reload_rechecks'],
                       cwd=os.environ['OPAL_TEST_ROOT'], check=True, timeout=150,
                       env=dict(os.environ, OPAL_TEST_HTTP_RELOAD_PORT=str(server.server_port)))
        assert len(joined) == 2, joined
    finally:
        server.shutdown()
        thread.join()
PY
