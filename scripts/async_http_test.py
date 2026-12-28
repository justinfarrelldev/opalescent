"""Separate loopback-only test: keep the ephemeral listener open throughout."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Queue
import gzip
import os
import ssl
import subprocess
import tempfile
import threading


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def handle(self):
        try:
            super().handle()
        except (BrokenPipeError, ConnectionResetError):
            if not getattr(self, 'path', '').startswith(('/redirect/', '/gzip/')):
                raise

    def upload(self):
        data = self.rfile.read(int(self.headers['Content-Length']))
        uploads.append((self.command, self.headers['Content-Type'], data))
        if self.path == '/redirect/write':
            return self.redirect(307, '/redirect/final')
        if self.path == '/lost':
            self.close_connection = True
            return
        self.send_response(201 if self.command == 'POST' else 200)
        self.send_header('Content-Length', '5')
        self.end_headers()
        self.wfile.write(b'saved')

    do_POST = do_PUT = do_PATCH = upload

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

    do_OPTIONS = do_DELETE = resource

    def do_HEAD(self):
        if self.path.startswith('/redirect/'):
            return self.redirect_resource()
        return self.resource()

    def redirect(self, status, *locations, body=b''):
        self.send_response(status)
        for location in locations:
            self.send_header('Location', location)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        if self.command != 'HEAD' and body:
            self.wfile.write(body)

    def redirect_resource(self):
        assert self.headers['Host'] == f'127.0.0.1:{self.server.server_port}'
        assert not any(self.headers.get(name) for name in ('Authorization', 'Proxy-Authorization', 'Cookie'))
        requests.append((self.path, self.client_address))
        name = self.path.removeprefix('/redirect/')
        if name == 'final':
            return self.redirect(200, body=b'good')
        if name == 'relative':
            return self.redirect(302, 'final', body=b'ignore me')
        if name == 'absolute':
            return self.redirect(302, f'HTTP://127.0.0.1:0{self.server.server_port}/redirect/final')
        if name == 'cross-origin':
            return self.redirect(303, f'http://127.0.0.1:{other.server_port}/redirect/recipient?locality=Test%20City')
        if name == 'different-host':
            return self.redirect(302, f'http://127.0.0.2:{self.server.server_port}/redirect/recipient')
        if name == 'different-scheme':
            return self.redirect(302, f'https://127.0.0.1:{self.server.server_port}/redirect/recipient')
        if name == 'loop':
            return self.redirect(301, '/redirect/loop')
        if name == 'bad-target':
            return self.redirect(308, 'file:///not-http')
        if name == 'userinfo':
            return self.redirect(307, f'http://user@127.0.0.1:{self.server.server_port}/redirect/final')
        if name == 'ambiguous':
            return self.redirect(302, 'final', 'other')
        if name == 'folded-location':
            return self.redirect(302, 'final\r\n invalid')
        if name == 'no-location':
            return self.redirect(302)
        raise AssertionError(self.path)

    def do_GET(self):
        if self.path.startswith('/redirect/'):
            return self.redirect_resource()
        if self.path == '/resource':
            return self.resource()
        if self.path.startswith('/gzip/'):
            return self.gzip_resource()
        requests.append((self.path, self.client_address))
        if self.path.startswith('/held/'):
            self.send_response(200)
            self.send_header('Content-Length', '1')
            self.end_headers()
            self.connection.settimeout(4)
            if not self.connection.recv(1):
                retired.put(self.client_address)
            self.close_connection = True
            return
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

    def gzip_resource(self):
        name = self.path.removeprefix('/gzip/')
        if name == 'bad':
            body = b'not gzip'
        elif name == 'members':
            body = gzip.compress(b'x' * 128) + gzip.compress(b'x' * 128)
        else:
            size = {'large': 257, 'stream-large': 16 * 1024 * 1024 + 1}.get(name, 256)
            body = gzip.compress(b'x' * size)
        if name == 'truncated':
            body = body[:-4]
        elif name == 'checksum':
            body = body[:-8] + bytes([body[-8] ^ 1]) + body[-7:]
        self.send_response(200)
        self.send_header('Content-Encoding', 'gzip\r\n\t, br' if name == 'folded-coding' else 'gZiP')
        if name == 'stacked':
            self.send_header('Content-Encoding', 'gzip')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class RedirectRecipient(Handler):
    def redirect_resource(self):
        disclosures.append((self.command, self.path))
        return self.redirect(200, body=b'good')


# Never route any private test destination through an ambient proxy.
os.environ['no_proxy'] = os.environ['NO_PROXY'] = '127.0.0.1,127.0.0.2,localhost,::1'
requests = []
disclosures = []
uploads = []
retired = Queue()
disconnected = threading.Event()
root = Path(__file__).resolve().parents[1]
project = root / 'test-projects/async-http'
compiler = Path(os.getenv('OPAL_COMPILER', root / 'target/debug/opalescent')).resolve()
subprocess.run([compiler, 'build'], cwd=project, check=True, timeout=30)
with (ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server,
      ThreadingHTTPServer(('127.0.0.1', 0), RedirectRecipient) as other):
    threads = [threading.Thread(target=listener.serve_forever, daemon=True) for listener in (server, other)]
    for thread in threads:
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
        sent = subprocess.check_output([project / 'target/program', base, 'uploads'], timeout=10)
        assert sent == b'saved\n', sent
        text = 'text/plain; charset=utf-8'
        creation = ('POST', text, 'café 7'.encode())
        assert uploads == [creation, ('PUT', 'application/octet-stream', b'\x00\xff\x00A'),
                           ('PATCH', text, b'')], uploads
        uploads.clear()
        lost = subprocess.check_output([project / 'target/program', base + '/lost', 'uploads'], timeout=10)
        assert lost == b'HttpConnectionError\n' and uploads == [creation], (lost, uploads)
        requests.clear()
        uploads.clear()
        compressed = subprocess.check_output([project / 'target/program', base, 'gzip'], timeout=12)
        redirected = subprocess.check_output([project / 'target/program', base, 'redirects'], timeout=10)
        assert not disclosures, disclosures
        expected_redirects = (b'200:4\n200:4\n' + b'HttpRedirectError\n' * 7 +
                              b'HttpProtocolError\n302:0\nHEAD 200:0\nHttpRedirectError\nPOST 307:0\n'
                              b'stream 4\nHttpRedirectError\nHttpRedirectError\n')
        expected_gzip = (b'256\n256\nHttpResponseSizeError\n' + b'HttpProtocolError\n' * 5 +
                         b'stream 256\nHttpProtocolError\nHttpResponseSizeError\nHttpProtocolError\n')
        assert redirected == expected_redirects, redirected
        assert compressed == expected_gzip, compressed
        paths = [path for path, _ in requests]
        assert paths == (['/redirect/relative', '/redirect/final', '/redirect/absolute', '/redirect/final',
                          '/redirect/cross-origin', '/redirect/different-host', '/redirect/different-scheme'] +
                         ['/redirect/loop'] * 6 + ['/redirect/bad-target', '/redirect/userinfo',
                          '/redirect/ambiguous', '/redirect/folded-location', '/redirect/no-location',
                          '/redirect/relative', '/redirect/final', '/redirect/cross-origin',
                          '/redirect/relative', '/redirect/final', '/redirect/bad-target',
                          '/redirect/cross-origin']), paths
        assert uploads == [('POST', text, b'write once')], uploads
        requests.clear()
        saturated = subprocess.check_output([project / 'target/program', base, 'pool'], timeout=10)
        assert saturated == b'HttpPoolFullError\n200\n', saturated
        assert [path for path, _ in requests] == [f'/held/{i}' for i in range(1, 5)] + ['/after-pool'], requests
        assert requests[-1][1] not in [peer for _, peer in requests[:-1]], requests
        assert {retired.get(timeout=2) for _ in range(4)} == {peer for _, peer in requests[:-1]}
    finally:
        server.shutdown()
        other.shutdown()
        for thread in threads:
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
