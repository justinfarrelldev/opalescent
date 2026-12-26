"""Separate loopback-only test: keep the ephemeral listener open throughout."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import os
import ssl
import subprocess
import tempfile
import threading


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def resource(self):
        assert self.path == '/resource' and not self.headers.get('Content-Length')
        requests.append((self.command, self.client_address))
        status, body = {'HEAD': (200, b'not delivered'), 'OPTIONS': (200, b'GET'),
                        'DELETE': (204, b''), 'GET': (404, b'gone')}[self.command]
        self.send_response(status)
        if status != 204:
            self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        if self.command != 'HEAD':
            self.wfile.write(body)

    do_HEAD = do_OPTIONS = do_DELETE = resource

    def do_GET(self):
        if self.path == '/resource':
            return self.resource()
        requests.append((self.path, self.client_address))
        if self.path == '/slow':
            self.connection.settimeout(4)
            if not self.connection.recv(1):
                disconnected.set()
            return
        body = b'Rain' if self.path == '/rain' else b'\xff\x00'
        if self.path == '/utf8':
            body = ('a' * 31 + '☀️').encode()
        if self.path == '/nul':
            body = b'never\x00truncate'
        if self.path == '/again':
            body = b'\xff\xff'
        if self.path in ('/limit', '/large'):
            body = b'x' * (256 if self.path == '/limit' else 257)
        self.send_response(404 if self.path == '/missing' else 200)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


# Never route the private test server through an ambient proxy.
os.environ['no_proxy'] = os.environ['NO_PROXY'] = '127.0.0.1,localhost,::1'
requests = []
disconnected = threading.Event()
root = Path(__file__).resolve().parents[1]
project = root / 'test-projects/async-http'
compiler = Path(os.getenv('OPAL_COMPILER', root / 'target/debug/opalescent')).resolve()
subprocess.run([compiler, 'build'], cwd=project, check=True, timeout=30)
with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        base = f'http://127.0.0.1:{server.server_port}'
        output = subprocess.check_output([project / 'target/program', base], timeout=10)
        assert output == b'200: 4\n404: 2\n200: 256\nHttpResponseSizeError\nTimeoutError\n200: 2\n', output
        assert [path for path, _ in requests] == ['/rain', '/missing', '/limit', '/large', '/slow', '/again']
        assert requests[0][1] == requests[1][1], 'did not reuse a completed connection'
        assert requests[-2][1] != requests[-1][1] and disconnected.wait(1)
        requests.clear()
        result = subprocess.check_output([project / 'target/program', base, 'inspect'], timeout=10)
        expected = 'Rain\nHttpStatusError\n' + 'a' * 31 + '☀️\nEmbeddedNulError\nInvalidUtf8Error\n'
        assert result == expected.encode(), result
        assert [path for path, _ in requests] == ['/rain', '/missing', '/utf8', '/nul', '/again']
        requests.clear()
        summary = subprocess.check_output([project / 'target/program', base, 'methods'], timeout=10)
        assert summary == b'200:0 200:3 204:0 404:4\n', summary
        assert [verb for verb, _ in requests] == ['HEAD', 'OPTIONS', 'DELETE', 'GET']
        assert len({address for _, address in requests}) == 1
    finally:
        server.shutdown()
        thread.join()

# A private, self-signed certificate with the correct IP must not be accepted.
# The application must fail through its typed result, without issuing any GET.
requests.clear()
with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
    key, cert = Path(directory) / 'key.pem', Path(directory) / 'cert.pem'
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                    '-subj', '/CN=127.0.0.1', '-addext', 'subjectAltName=IP:127.0.0.1',
                    '-keyout', key, '-out', cert], check=True, timeout=15, stderr=subprocess.PIPE)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        base = f'https://127.0.0.1:{server.server_port}'
        output = subprocess.check_output([project / 'target/program', base], timeout=10)
        assert output == b'HttpTlsError\n' * 6 and not requests, output
    finally:
        server.shutdown()
        thread.join()
