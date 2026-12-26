#!/usr/bin/env python3
"""A private peer verifies wire correlation, strict decoding and no automatic replay."""
import socket
import subprocess
import sys


unknown = b'504 Outcome unknown. Do not retry automatically.\n'


def request(reply, expected=unknown, query='SHOW TABLES;'):
    with socket.create_server(('127.0.0.1', 0)) as server:
        server.settimeout(5)
        address = '127.0.0.1:' + str(server.getsockname()[1])
        with subprocess.Popen([sys.argv[1], '--client', address, query], stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as child:
            try:
                peer, _ = server.accept()
                with peer:
                    peer.settimeout(5)
                    with peer.makefile('rb') as stream:
                        data = b'1\n' + query.encode()
                        assert stream.read(4) == len(data).to_bytes(4, 'big')
                        assert stream.read(len(data)) == data
                        if reply is not None:
                            peer.sendall(len(reply).to_bytes(4, 'big') + reply)
                        peer.shutdown(socket.SHUT_WR)
                        assert not stream.read(1), 'second request sent on original connection'
                output, errors = child.communicate(timeout=5)
                audit = b'async RC audit passed\n' if '--audit' in sys.argv else b''
                assert errors == audit and not child.returncode, (child.returncode, errors[:500])
                assert output == expected, output[:500]
                server.setblocking(False)
                try:
                    extra, _ = server.accept()
                except BlockingIOError:
                    return
                extra.close()
                raise AssertionError('unexpected second connection')
            finally:
                if child.poll() is None:
                    child.kill()


request(b'1\n200\nTables: users', b'200 Tables: users\n')
request(b'1\n400\nUnknownTable', b'400 UnknownTable\n')
rows = 'id | title\n1 | Café\n'.encode() * 100
request(b'1\n200\n' + rows, b'200 ' + rows + b'\n')
request(None, query='INSERT INTO users VALUES (1);')
for invalid in (b'2\n200\nOK', b'1\n999\nOK', b'1\n200\n\xff', b'1\n200\nA\0B', b'bad'):
    request(invalid)
print('Database client: correlated multiline replies, lost acknowledgement and malformed data passed')
