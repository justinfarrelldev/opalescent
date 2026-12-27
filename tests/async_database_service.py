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

from async_database_wire import read_exact, receive_frame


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


def tcp(peer, serial, statement, expected=200):
    data = f'{serial}\n{statement}'.encode()
    peer.sendall(len(data).to_bytes(4, 'big') + data)
    label, status, value = receive_frame(peer).split('\n', 2)
    assert (label, status) == (str(serial), str(expected)), value
    return value


class FragmentedReply:
    """Force legal short reads from the actual loopback socket, even for the prefix."""
    def __init__(self, peer):
        self.peer = peer
        self.sendall = peer.sendall

    def recv(self, size, flags=0):
        return self.peer.recv(min(size, 2 if size <= 4 else 997), flags)


def result_boundary(peer, http):
    # Fill the presentation budget exactly, counting non-ASCII bytes, the
    # escaped pipe, separators, and the extra digit in the row count.
    tcp(peer, 100, 'CREATE TABLE limits (s TEXT);')
    prefix = '雪|' + 'x' * 3268
    for serial in range(101, 120):
        assert tcp(peer, serial, f"INSERT INTO limits VALUES ('{prefix}');") == '1 row inserted.'
    request(http, f"INSERT INTO limits VALUES ('{prefix}y');")
    query = 'SELECT * FROM limits;'
    line = prefix.replace('|', '\\|')
    exact = 's' + ('\n' + line) * 20 + 'y\n20 rows returned.'
    assert len(exact.encode()) == 65500
    assert tcp(FragmentedReply(peer), 2147483647, query) == request(http, query) == exact
    assert request(http, f"UPDATE limits SET s = '{prefix}yz' WHERE s = '{prefix}y';", 413)
    # Replace just the final row without requiring an oversized SQL request.
    request(http, f"DELETE FROM limits WHERE s = '{prefix}y';")
    request(http, f"INSERT INTO limits VALUES ('{prefix}yz');")
    assert tcp(peer, 120, query, 413) == request(http, query, 413) == 'Result too large. Use LIMIT.'
    limited = 'SELECT * FROM limits LIMIT 1;'
    assert tcp(peer, 121, limited) == request(http, limited) == f's\n{line}\n1 rows returned.'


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
        result_boundary(peer, http)
        idle_web = http.sock
        # A 100 response is the barrier: this body has already been admitted
        # by the transport. It must not hold the service open indefinitely.
        upload = stack.enter_context(socket.create_connection(web, timeout=4))
        upload.sendall(b'POST /query HTTP/1.1\r\nHost: test\r\nExpect: 100-continue\r\n'
                       b'Content-Length: 100\r\n\r\n')
        interim = b'HTTP/1.1 100 Continue\r\n\r\n'
        assert read_exact(upload, len(interim)) == interim
    assert not upload.recv(1)
    assert not peer.recv(1) and not idle.recv(1) and not idle_web.recv(1)
    with service(snapshot) as (_, web):
        with contextlib.closing(HTTPConnection(*web, timeout=4)) as restarted:
            assert request(restarted, 'SELECT * FROM users;') == rows
print('Database: shared HTTP/TCP state, malformed requests, idle shutdown and explicit SAVE restart passed')
