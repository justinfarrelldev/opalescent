#!/usr/bin/env python3
"""Exercise the scoped client over ephemeral loopback, with a suspended write budget."""
import socket
import subprocess
import sys
from pathlib import Path

audit = '--audit' in sys.argv
project = Path.cwd() if audit else Path(__file__).resolve().parents[1] / 'test-projects' / 'async-tcp'


def exchange(wire, expected, error=None):
    with socket.create_server(('127.0.0.1', 0)) as server:
        server.settimeout(4)
        address = '127.0.0.1:' + str(server.getsockname()[1])
        with subprocess.Popen([project / 'target/program', address], stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as child:
            try:
                peer, _ = server.accept()
                with peer:
                    peer.settimeout(4)
                    for part in (wire[:1], wire[1:4], wire[4:]):
                        peer.sendall(part)
                    peer.shutdown(socket.SHUT_WR)
                    with peer.makefile('rb') as stream:
                        received = stream.read(len(expected) + 1)
                    assert received == expected, received[:50]
                output, errors = child.communicate(timeout=4)
                assert child.returncode == int(error is not None), (child.returncode, errors)
                if audit:
                    assert errors.count(b'async RC audit passed\n') == 1, errors[:500]
                    errors = errors.replace(b'async RC audit passed\n', b'')
                if error:
                    assert error in errors + output, (output, errors)
                else:
                    assert not output and not errors, (output, errors)
            finally:
                if child.poll() is None:
                    child.kill()


exchange(b'', b'')
for payload in (b'\0', bytes(range(256)) * 16):
    frame = len(payload).to_bytes(4, 'big') + payload
    exchange(frame, frame)
exchange(b'\0\0', b'', b'TcpTruncatedFrameError')
exchange(b'\0\0\0\2x', b'', b'TcpTruncatedFrameError')
exchange(b'\xff' * 4, b'', b'InvalidTcpFrameSizeError')
print('Scoped TCP client: suspended budget, exact binary echo, EOF, truncation and size passed')
