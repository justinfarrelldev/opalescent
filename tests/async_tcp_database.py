"""Exercise the real TCP client and state owner, never a public endpoint."""
import contextlib
import select
import signal
import socket
import subprocess
import sys


PROGRAM = 'target/program'
AUDIT = '--audit' in sys.argv


def wire(identifier, statement):
    data = f'{identifier}\n{statement}'.encode()
    return len(data).to_bytes(4, 'big') + data


def read_exact(peer, size):
    data = bytearray()
    while len(data) < size:
        piece = peer.recv(size - len(data))
        assert piece, (size, len(data))
        data.extend(piece)
    return data.decode()


def receive(peer, identifier, status=200):
    header = peer.recv(4, socket.MSG_WAITALL)
    assert len(header) == 4, header
    size = int.from_bytes(header, 'big')
    assert 0 < size <= 65536, size
    message = read_exact(peer, size)
    serial, code, body = message.split('\n', 2)
    assert (serial, code) == (str(identifier), str(status)), message
    return body


def query(peer, identifier, statement, status=200):
    peer.sendall(wire(identifier, statement))
    return receive(peer, identifier, status)


def audit(errors):
    if AUDIT:
        assert errors.count(b'async RC audit passed') == 1, errors[:1500]


@contextlib.contextmanager
def service():
    with subprocess.Popen([PROGRAM], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            assert select.select([child.stdout], [], [], 6)[0], 'bind timeout'
            label, endpoint = child.stdout.readline().decode().strip().split()
            host, port = endpoint.split(':')
            assert label == 'TCP' and host == '127.0.0.1'
            yield (host, int(port))
            child.send_signal(signal.SIGINT)
            output, errors = child.communicate(timeout=6)
            assert child.returncode == 0 and not output, errors[:1800]
            audit(errors)
        finally:
            if child.poll() is None:
                child.kill()
                print(child.communicate()[1][:1800], file=sys.stderr)


def connect(address):
    return socket.create_connection(address, timeout=4)


with contextlib.ExitStack() as stack:
    with service() as address:
        idle = stack.enter_context(connect(address))
        idle.sendall(b'\0\0')
        first = stack.enter_context(connect(address))
        second = stack.enter_context(connect(address))
        query(first, 1, 'CREATE TABLE users (id INT, name TEXT);')
        first.sendall(wire(2, "INSERT INTO users VALUES (42, 'Justin');"))
        second.sendall(wire(3, "INSERT INTO users VALUES (43, 'Ada');"))
        receive(second, 3)
        receive(first, 2)
        query(first, 4, 'BAD QUERY;', 400)
        rows = query(first, 5, 'SELECT * FROM users;')
        assert 'Justin' in rows and 'Ada' in rows and '\n' in rows, rows
        query(second, 6, 'QUIT;')
        assert not second.recv(1)
        query(first, 7, 'SAVE;')
        for octet in wire(8, "INSERT INTO users VALUES (44, 'Zoë');"):
            first.sendall(bytes([octet]))
        receive(first, 8)
        client = subprocess.run([PROGRAM, '--client', f'{address[0]}:{address[1]}', 'SELECT * FROM users;'],
                                capture_output=True, timeout=5, check=True)
        assert client.stdout.startswith(b'200 ') and 'Zoë' in client.stdout.decode(), client.stdout
        audit(client.stderr)
        before = query(first, 9, 'SELECT * FROM users;')
        assert 'Zoë' in before
        # In every case the prefix up to the fault is a valid mutation.
        # Wait for EOF before checking state, not a timing approximation.
        mutation = wire(10, "INSERT INTO users VALUES (45, 'Never');")[4:]
        for suffix in (b'\xff', b'\0', b''):
            with connect(address) as rejected:
                rejected.sendall((len(mutation) + 1).to_bytes(4, 'big') + mutation + suffix)
                rejected.shutdown(socket.SHUT_WR)
                assert not rejected.recv(1)
            assert query(first, 11, 'SELECT * FROM users;') == before
        with connect(address) as lost:
            lost.sendall(wire(12, "INSERT INTO users VALUES (46, 'Committed');"))
            # One byte proves the reply began, but cannot identify its status.
            assert len(lost.recv(1)) == 1
        assert query(first, 13, 'SELECT * FROM users;').count('Committed') == 1
        # Idle and first own two permits. Synchronize six more via a reply
        # from each before submitting the ninth connection.
        held = [stack.enter_context(connect(address)) for _ in range(6)]
        for index, peer in enumerate(held, 14):
            query(peer, index, 'SHOW TABLES;')
        with connect(address) as queued:
            queued.sendall(wire(20, "INSERT INTO users VALUES (47, 'Queued');"))
            assert 'Queued' not in query(first, 21, 'SELECT * FROM users;')
            assert not select.select([queued], [], [], 0)[0]
            query(held.pop(), 22, 'QUIT;')
            receive(queued, 20)
            assert query(first, 23, 'SELECT * FROM users;').count('Queued') == 1
    assert not idle.recv(1) and not first.recv(1)

with service() as address, connect(address) as peer:
    assert query(peer, 10, 'SELECT * FROM users;') == rows
print('TCP database: concurrent inserts, stalled reader, correlated replies, client, SAVE and restart passed')
