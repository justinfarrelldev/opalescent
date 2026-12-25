"""Separate, private loopback integration gate. Run after building the server."""
import argparse
import select
import signal
import socket
import subprocess
from pathlib import Path


def exchange(endpoint, *chunks):
    with socket.create_connection(endpoint, timeout=7) as peer:
        for chunk in chunks:
            peer.sendall(chunk)
        peer.shutdown(socket.SHUT_WR)
        with peer.makefile('rb') as stream:
            line = stream.readline(64)
            assert stream.read(1) == b'', 'expected one reply then EOF'
            return line


def request(endpoint, query):
    data = query.encode('utf-8')
    return exchange(endpoint, len(data).to_bytes(4, 'big'), data)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--audit', action='store_true', help='requires the instrumented server')
    audit = parser.parse_args().audit
    program = Path.cwd() / 'target' / 'program'
    with subprocess.Popen([program], stdout=subprocess.PIPE) as server:
        try:
            assert select.select([server.stdout], [], [], 8)[0], 'listener not ready'
            host, port = server.stdout.readline(64).decode('ascii').strip().split(':')
            assert host == '127.0.0.1' and 0 < int(port) <= 65535
            endpoint = (host, int(port))
            create = 'CREATE TABLE users (id INT, name TEXT);'
            # The instrumented server loses the first response after two bytes.
            assert request(endpoint, create) == (b'OK' if audit else b'OK CREATE\n')
            assert request(endpoint, create) == b'ERR QUERY\n'
            assert exchange(endpoint, b'\xff' * 4) == b'ERR SIZE\n'
            assert exchange(endpoint, b'\0\0') == b'ERR TRUNCATED\n'
            assert exchange(endpoint, b'') == b''
            insert = "INSERT INTO users VALUES (1, 'Zoë');".encode()
            size = len(insert).to_bytes(4, 'big')
            assert exchange(endpoint, size, insert[:-1]) == b'ERR TRUNCATED\n'
            for suffix in (b'\x00', b'\xff'):
                assert exchange(endpoint, (len(insert) + 1).to_bytes(4, 'big'), insert + suffix) == b'ERR TEXT\n'
            split = insert.index(b'\xab')
            assert exchange(endpoint, size[:1], size[1:], insert[:split], insert[split:]) == b'OK INSERT\n'
            assert request(endpoint, 'SELECT * FROM users;') == b'ERR QUERY\n'
            assert request(endpoint, 'SAVE;') == b'ERR QUERY\n'
            assert request(endpoint, "UPDATE users SET name = 'Ada' WHERE id = 1;") == b'OK UPDATE\n'
            assert request(endpoint, 'DELETE FROM users;') == b'OK DELETE\n'
            if audit:
                retry = 'CREATE TABLE retry (id INT);'
                failure = request(endpoint, retry)
                assert failure == b'ERR MEMORY\n', failure
                assert request(endpoint, retry) == b'OK CREATE\n'
                with socket.create_connection(endpoint, timeout=8) as peer:
                    peer.sendall((4095).to_bytes(4, 'big'))
                    assert peer.recv(1) == b'', 'incomplete request must expire'
                assert request(endpoint, create) == b'ERR QUERY\n'
                with socket.create_connection(endpoint, timeout=8) as peer:
                    peer.sendall((4094).to_bytes(4, 'big'))
                    assert peer.recv(1) == b'', 'shutdown must close the pending reader'
                    assert server.wait(timeout=8) == 0
        finally:
            server.send_signal(signal.SIGINT)
            try:
                server.wait(timeout=8)
            except subprocess.TimeoutExpired:
                server.kill()
                raise
        assert server.returncode == 0, server.returncode
    print('loopback: independent connections, bounded frames, four mutations, shutdown passed')
