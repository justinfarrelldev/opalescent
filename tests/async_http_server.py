"""Exercise generated exchange callbacks only on private loopback sockets."""
import signal
import socket
import struct
import subprocess
import sys
import time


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


def check_reset(address):
    head = (b'POST /echo HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\n'
            b'Content-Length: 4\r\n\r\n')
    interim = b'HTTP/1.1 100 Continue\r\n\r\n'
    with socket.create_connection(address, timeout=3) as held, held.makefile('rb') as held_body:
        held.sendall(head)
        assert held_body.read(len(interim)) == interim
        with socket.create_connection(address, timeout=3) as reset, reset.makefile('rb') as reset_body:
            reset.sendall(head + b'x')
            assert reset_body.read(len(interim)) == interim
            reset.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
        # Both handler slots were admitted. The next request can run only
        # after the reset session is retired, while the other body stays open.
        with socket.create_connection(address, timeout=3) as next_peer, next_peer.makefile('rb') as next_body:
            next_peer.sendall(b'POST /echo HTTP/1.1\r\nHost: x\r\nConnection: close\r\n'
                              b'Content-Length: 2\r\n\r\nok')
            response(next_body, 200, b'ok', close=True)
        held.sendall(b'held')
        response(held_body, 200, b'held')


def exercise(server, address):
    check_reset(address)

    def connect():
        return socket.create_connection(address, timeout=3)

    with connect() as idle, connect() as peer, peer.makefile('rb') as stream:
        idle.sendall(b'GET /')
        peer.sendall(b'POST /echo HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\n'
                     b'Transfer-Encoding: chunked\r\n\r\n')
        assert stream.readline(100) == b'HTTP/1.1 100 Continue\r\n'
        assert stream.readline(100) == b'\r\n'
        for part in [b'1; note="semicolon; escaped quote\\',
                     b'""\r\n\0\r', b'\n2;flag\r\n\xffa\r\n0; last=done\r\n\r\n',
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
                     b'10000 \t; sequence = 1\r\n' + payload + b'\r\n10000; sequence=2\r\n' + payload +
                     b'\r\n0;end=""\r\n\r\n'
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
            # More than five seconds overall, but neither idle interval
            # crosses the deadline: receiving a byte must renew the budget.
            time.sleep(3)
            active.sendall(b'd')
            time.sleep(3)
            active.sendall(b'oneGET /late HTTP/1.1\r\nHost: x\r\n\r\n')
            response(body, 200, b'done', close=True)


def drain_with_idle_body(server, address):
    with socket.create_connection(address, timeout=3) as peer, peer.makefile('rb') as stream:
        peer.sendall(b'POST /echo HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\n'
                     b'Content-Length: 4\r\n\r\n')
        assert stream.readline(100) == b'HTTP/1.1 100 Continue\r\n'
        assert stream.readline(100) == b'\r\n'
        peer.sendall(b'x')
        server.send_signal(signal.SIGINT)
        # Neither send the missing bytes nor close the socket to release the handler.
        assert server.wait(timeout=8) == 0
        assert stream.read(1) == b''


def run(exercise, expected_output=b''):
    with subprocess.Popen(['target/program'], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as server:
        try:
            announcement = server.stdout.readline(256)
            assert announcement.startswith(b'HTTP 127.0.0.1:'), announcement
            exercise(server, ('127.0.0.1', int(announcement.split(b':')[1])))
            assert server.wait(timeout=5) == 0
        finally:
            if server.poll() is None:
                server.kill()
            output, errors = server.communicate(timeout=3)
            if errors:
                sys.stderr.buffer.write(errors)
        assert output == expected_output, output
        assert errors == (b'async RC audit passed\n' if '--audit' in sys.argv else b''), errors


run(exercise)
run(drain_with_idle_body, b'body read failed: TcpReadError: TimeoutError\n')
print('HTTP exchanges: reset recovery, binary echo, chunk extensions, pipelining, limits and idle shutdown passed')
