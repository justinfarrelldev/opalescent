"""Run both public transports against one disposable snapshot on loopback."""
import contextlib
from http.client import HTTPConnection
import pathlib
import signal
import socket
import subprocess
import sys
import tempfile
import urllib.parse


@contextlib.contextmanager
def service(snapshot):
    with subprocess.Popen(['target/program', '--serve', snapshot], stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            endpoints = dict(child.stdout.readline().decode().strip().split() for _ in range(2))
            host, port = endpoints['TCP'].split(':')
            uri = urllib.parse.urlsplit(endpoints['HTTP'])
            assert host == uri.hostname == '127.0.0.1' and uri.path == '/query', endpoints
            yield (host, int(port)), (host, uri.port)
            child.send_signal(signal.SIGINT)
            # The service grace is shorter than the 5s HTTP upload timeout.
            output, errors = child.communicate(timeout=3)
            assert child.returncode == 0 and not output, (child.returncode, output, errors[:2000])
            assert errors == (b'async RC audit passed\n' if '--audit' in sys.argv else b''), errors
        finally:
            if child.poll() is None:
                child.kill()
                print(child.communicate()[1][:2000], file=sys.stderr)


def request(connection, statement, status=200, path='/query', method='POST'):
    payload = statement.encode() if isinstance(statement, str) else statement
    connection.request(method, path, payload)
    reply = connection.getresponse()
    text = reply.read().decode()
    assert reply.status == status, (reply.status, text)
    assert reply.getheader('Content-Type') == 'text/plain; charset=utf-8'
    if status == 405:
        assert reply.getheader('Allow') == 'POST'
    if statement == 'QUIT;':
        assert reply.getheader('Connection') == 'close' and connection.sock is None
    return text


def tcp(peer, serial, statement):
    data = f'{serial}\n{statement}'.encode()
    peer.sendall(len(data).to_bytes(4, 'big') + data)
    size = int.from_bytes(peer.recv(4, socket.MSG_WAITALL), 'big')
    assert 0 < size <= 65536
    label, status, value = peer.recv(size, socket.MSG_WAITALL).decode().split('\n', 2)
    assert (label, status) == (str(serial), '200'), value
    return value


with tempfile.TemporaryDirectory() as directory, contextlib.ExitStack() as stack:
    snapshot = pathlib.Path(directory) / 'service.odb'
    with service(snapshot) as (address, web):
        peer = stack.enter_context(socket.create_connection(address, timeout=4))
        idle = stack.enter_context(socket.create_connection(web, timeout=4))
        idle.sendall(b'POST /que')
        http = HTTPConnection(*web, timeout=4)
        stack.callback(http.close)
        tcp(peer, 1, 'CREATE TABLE users (id INT, name TEXT);')
        request(http, "INSERT INTO users VALUES (42, 'Zoë');")
        original = http.sock
        assert original is not None
        for data in [b'BAD QUERY;', b'DELETE FROM users;\x00', b'DELETE FROM users;\xff']:
            request(http, data, 400)
        rows = tcp(peer, 2, 'SELECT * FROM users;')
        assert 'Zoë' in rows and request(http, 'SELECT * FROM users;') == rows
        assert http.sock is original
        request(http, 'SAVE;')
        assert request(http, 'QUIT;') == 'Goodbye.'
        assert request(http, 'SELECT * FROM users;') == rows
        with socket.create_connection(web, timeout=4) as partial:
            partial.sendall(b'POST /query HTTP/1.1\r\nHost: test\r\nContent-Length: 100\r\n\r\nDELETE FROM users;')
            partial.shutdown(socket.SHUT_WR)
            with partial.makefile('rb') as rejected:
                assert rejected.readline(512).startswith(b'HTTP/1.1 400 ')
        assert tcp(peer, 20, 'SELECT * FROM users;') == rows
        request(http, b'', 405, method='GET')
        request(http, b'', 404, path='/missing')
        request(http, b'x' * 4097, 413)
        tcp(peer, 3, "INSERT INTO users VALUES (43, 'Unsaved');")
        assert 'Unsaved' in request(http, 'SELECT * FROM users;')
        idle_web = http.sock
        # A 100 response is the barrier: this body has already been admitted
        # by the transport. It must not hold the service open indefinitely.
        upload = stack.enter_context(socket.create_connection(web, timeout=4))
        upload.sendall(b'POST /query HTTP/1.1\r\nHost: test\r\nExpect: 100-continue\r\n'
                       b'Content-Length: 100\r\n\r\n')
        interim = b'HTTP/1.1 100 Continue\r\n\r\n'
        assert upload.recv(len(interim), socket.MSG_WAITALL) == interim
    assert not upload.recv(1)
    assert not peer.recv(1) and not idle.recv(1) and not idle_web.recv(1)
    with service(snapshot) as (_, web):
        with contextlib.closing(HTTPConnection(*web, timeout=4)) as restarted:
            assert request(restarted, 'SELECT * FROM users;') == rows
print('Database: shared HTTP/TCP state, malformed requests, idle shutdown and explicit SAVE restart passed')
