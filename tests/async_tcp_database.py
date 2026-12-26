"""Exercise the real TCP client and state owner, never a public endpoint."""
import contextlib
import os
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
def service(mode):
    env = dict(os.environ, OPAL_DATABASE_AUDIT=mode)
    with subprocess.Popen([PROGRAM], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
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
            if AUDIT:
                assert f'database {mode} verified'.encode() in errors, errors[:1500]
        finally:
            if child.poll() is None:
                child.kill()
                print(child.communicate()[1][:1800], file=sys.stderr)


def connect(address):
    return socket.create_connection(address, timeout=4)


with contextlib.ExitStack() as stack:
    with service('mutations') as address:
        idle = stack.enter_context(connect(address))
        idle.sendall(b'\0\0')
        first = stack.enter_context(connect(address))
        second = stack.enter_context(connect(address))
        query(first, 1, 'CREATE TABLE users (id INT, name TEXT);')
        first.sendall(wire(2, "INSERT INTO users VALUES (42, 'Justin');"))
        second.sendall(wire(3, "INSERT INTO users VALUES (43, 'Ada');"))
        receive(second, 3)
        receive(first, 2)
        first.sendall(wire(4, 'BAD QUERY;'))
        second.sendall(wire(5, 'SELECT * FROM users;'))
        rows = receive(second, 5)
        receive(first, 4, 400)
        assert query(first, 50, 'SELECT * FROM users;') == rows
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
        if AUDIT:
            lost = subprocess.run([PROGRAM, '--client', f'{address[0]}:{address[1]}',
                                   "INSERT INTO users VALUES (46, 'Committed');"],
                                  env=dict(os.environ, OPAL_DATABASE_AUDIT='client'),
                                  capture_output=True, timeout=5, check=True)
            assert lost.stdout == b'504 Outcome unknown. Do not retry automatically.\n', lost.stdout
            assert b'database client verified' in lost.stderr, lost.stderr[:1000]
            audit(lost.stderr)
            print('TCP lost reply: 2 prefix bytes, one connection, one INSERT, 504 without retry')
        else:
            with connect(address) as lost:
                lost.sendall(wire(12, "INSERT INTO users VALUES (46, 'Committed');"))
                assert len(lost.recv(1)) == 1
        assert query(first, 13, 'SELECT * FROM users;').count('Committed') == 1
    assert not idle.recv(1) and not first.recv(1)

# A fresh server gives all eight handlers a new read deadline. The runtime
# audit observes first reads and the specific permit released by QUIT.
with contextlib.ExitStack() as stack:
    with service('saturation') as address:
        held = [stack.enter_context(connect(address)) for _ in range(8)]
        first = held[0]
        for index, peer in enumerate(held, 30):
            query(peer, index, 'SHOW TABLES;')
        with connect(address) as queued:
            queued.sendall(wire(20, "INSERT INTO users VALUES (47, 'Queued');"))
            assert 'Queued' not in query(first, 21, 'SELECT * FROM users;')
            assert not select.select([queued], [], [], 0)[0]
            query(held.pop(), 22, 'QUIT;')
            receive(queued, 20)
            assert query(first, 23, 'SELECT * FROM users;').count('Queued') == 1
    assert all(not peer.recv(1) for peer in held)
    if AUDIT:
        print('TCP saturation: ninth accept and read after explicit QUIT, all nine descriptors closed')

with service('restart') as address, connect(address) as peer:
    assert query(peer, 10, 'SELECT * FROM users;') == rows
print('TCP database: concurrent inserts, stalled reader, correlated replies, client, SAVE and restart passed')
