"""Separate loopback-only test: keep the ephemeral listener open throughout."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import os
import subprocess
import threading


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def do_GET(self):
        requests.append((self.path, self.client_address))
        if self.path == '/slow':
            self.connection.settimeout(4)
            if not self.connection.recv(1):
                disconnected.set()
            return
        body = b'Rain' if self.path == '/rain' else b'\xff\x00'
        self.send_response(404 if self.path == '/missing' else 200)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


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
        assert output == b'200: 4\n404: 2\nTimeoutError\n200: 2\n', output
        assert [path for path, _ in requests] == ['/rain', '/missing', '/slow', '/again']
        assert requests[0][1] == requests[1][1], 'did not reuse a completed connection'
        assert requests[2][1] != requests[3][1] and disconnected.wait(1)
    finally:
        server.shutdown()
        thread.join()
