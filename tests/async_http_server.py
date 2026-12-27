"""Exercise generated exchange callbacks only on private loopback sockets."""
import signal
import socket
import subprocess
import sys


def response(stream, status, payload, *, close=False, head=False):
    line = stream.readline(512)
    assert line.startswith(f'HTTP/1.1 {status} '.encode()), line
    headers = {}
    while True:
        line = stream.readline(512)
        if line == b'\r\n':
            break
        name, value = line.rstrip().split(b': ', 1)
        assert name not in headers
        headers[name] = value
    assert headers[b'Content-Length'] == str(len(payload)).encode(), headers
    assert (headers.get(b'Connection') == b'close') == close, headers
    if not head:
        assert stream.read(len(payload)) == payload
    if close:
        assert not stream.read(1)


def exercise(address):
    def connect():
        return socket.create_connection(address, timeout=3)

    with connect() as idle, connect() as peer, peer.makefile('rb') as stream:
        idle.sendall(b'GET /')
        peer.sendall(b'POST /echo HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\n'
                     b'Transfer-Encoding: chunked\r\n\r\n')
        assert stream.readline(100) == b'HTTP/1.1 100 Continue\r\n'
        assert stream.readline(100) == b'\r\n'
        for part in [b'1\r\n\0\r', b'\n2\r\n\xffa\r\n0\r\n\r\n',
                     b'HEAD /test HTTP/1.1\r\nHost: x\r\n\r\n',
                     b'GET /after HTTP/1.1\r\nHost: x\r\n\r\n']:
            peer.sendall(part)
        response(stream, 200, b'\0\xffa')
        response(stream, 404, b'HEAD /test', head=True)
        response(stream, 404, b'GET /after')
        payload = bytes(range(256)) * 256
        peer.sendall(b'POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 65536\r\n\r\n' + payload)
        response(stream, 200, payload)
        # The body spans many pull windows and contains NUL and invalid UTF-8.
        # The decoder must not count framing or consume the next request.
        peer.sendall(b'POST /count HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n'
                     b'10000\r\n' + payload + b'\r\n10000\r\n' + payload + b'\r\n0\r\n\r\n'
                     b'GET /next HTTP/1.1\r\nHost: x\r\n\r\n')
        response(stream, 200, b'131072')
        response(stream, 404, b'GET /next')
        peer.sendall(b'POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 65537\r\n\r\n')
        response(stream, 413, b'rejected', close=True)
        with connect() as bad, bad.makefile('rb') as rejected:
            bad.sendall(b'GET / HTTP/1.1\r\nHost: x\r\nHost: y\r\n\r\n')
            response(rejected, 400, b'', close=True)
        with connect() as active, active.makefile('rb') as body:
            active.sendall(b'POST /echo HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\n'
                           b'Content-Length: 4\r\n\r\n')
            assert body.readline(100) == b'HTTP/1.1 100 Continue\r\n'
            assert body.readline(100) == b'\r\n'
            server.send_signal(signal.SIGINT)
            assert idle.recv(1) == b''  # Stop is visible before completing this body.
            active.sendall(b'doneGET /late HTTP/1.1\r\nHost: x\r\n\r\n')
            response(body, 200, b'done', close=True)


with subprocess.Popen(['target/program'], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as server:
    try:
        announcement = server.stdout.readline(256)
        assert announcement.startswith(b'HTTP 127.0.0.1:'), announcement
        exercise(('127.0.0.1', int(announcement.split(b':')[1])))
        assert server.wait(timeout=5) == 0
    finally:
        if server.poll() is None:
            server.kill()
        _, errors = server.communicate(timeout=3)
        if errors:
            sys.stderr.buffer.write(errors)
    assert errors == (b'async RC audit passed\n' if '--audit' in sys.argv else b''), errors
print('HTTP exchanges: stalled peer, binary echo, pipelining, limits and admitted shutdown passed')
