"""Real ephemeral loopback only: one stalled peer must not exclude a healthy peer."""
import select
import socket
import subprocess
import sys


def frame(data):
    return len(data).to_bytes(4, 'big') + data


def exchange(address, data):
    with socket.create_connection(address, timeout=4) as peer:
        wire = frame(data)
        peer.sendall(wire)
        with peer.makefile('rb') as stream:
            assert stream.read(len(wire) + 1) == wire


with subprocess.Popen(['target/program'], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
    try:
        assert select.select([child.stdout], [], [], 5)[0], 'listener did not bind'
        host, port = child.stdout.readline().decode().strip().split(':')
        assert host == '127.0.0.1'
        address = (host, int(port))
        with socket.create_connection(address, timeout=5) as idle:
            idle.sendall(b'\0\0')
            for index in range(16):
                exchange(address, bytes([index]) * 4096)
            with socket.create_connection(address, timeout=4) as invalid:
                invalid.sendall(b'\xff' * 4)
                assert invalid.recv(1) == b''
            exchange(address, b'still healthy')
            exchange(address, b'stop')
            assert idle.recv(1) == b''
        output, errors = child.communicate(timeout=5)
        assert child.returncode == 1 and not output and b"invalid digit 's' in input" in errors, errors[:500]
        if '--audit' in sys.argv:
            assert errors.count(b'async RC audit passed') == 1, errors[:500]
        print('TCP each: stalled peer, permit reuse, malformed frame and sibling cancellation passed')
    finally:
        if child.poll() is None:
            child.kill()
