"""Pause the real storage worker at publication, never the scheduler."""
import os
from pathlib import Path
import re
import select
import signal
import socket
import subprocess
import tempfile
from urllib.parse import urlsplit

from async_database_wire import read_exact, receive_frame as receive


def send(peer, query):
    payload = query.encode()
    peer.sendall(len(payload).to_bytes(4, 'big') + payload)


def drain(child, barrier, snapshot):
    endpoints = dict(child.stdout.readline().decode().strip().split() for _ in range(2))
    host, port = endpoints['TCP'].split(':')
    web = urlsplit(endpoints['HTTP'])
    assert host == web.hostname == '127.0.0.1'
    address = (host, int(port))
    with socket.create_connection(address, timeout=3) as saved, \
            socket.create_connection(address, timeout=3) as idle, \
            socket.create_connection((host, web.port), timeout=3) as late:
        send(saved, '1\nCREATE TABLE users (id INT);')
        assert receive(saved).startswith('1\n200\n')
        send(idle, '2\nSELECT * FROM users;')
        assert receive(idle).startswith('2\n200\n')
        # The late query has a session but no admission to the database.
        body = b'INSERT INTO users VALUES (99);'
        late.sendall(b'POST /query HTTP/1.1\r\nHost: test\r\nExpect: 100-continue\r\n'
                     b'Content-Length: %d\r\n\r\n' % len(body))
        interim = b'HTTP/1.1 100 Continue\r\n\r\n'
        assert read_exact(late, len(interim)) == interim
        send(saved, '3\nSAVE;')
        assert read_exact(barrier, 1) == b'R' and not snapshot.exists()
        child.send_signal(signal.SIGINT)
        # Intentional idle EOF is proof that the admission seal has run.
        assert idle.recv(1) == b''
        late.sendall(body)
        with late.makefile('rb') as reply:
            assert reply.readline(512).startswith(b'HTTP/1.1 503 ')
            assert reply.read(1024).endswith(b'Busy: request not admitted.')
        assert read_exact(barrier, 1) == b'E', 'a rejected request entered the queue'
        barrier.sendall(b'G')
        assert receive(saved) == '3\n200\nDatabase saved.'
        assert not saved.recv(1) and snapshot.is_file()
    stdout, stderr = child.communicate(timeout=3)
    assert child.returncode == 0 and stdout == b'' and stderr == b'async RC audit passed\n', (stdout, stderr)


def disconnect(child, barrier, snapshot):
    endpoints = dict(child.stdout.readline().decode().strip().split() for _ in range(2))
    host, port = endpoints['TCP'].split(':')
    assert host == '127.0.0.1'
    address = (host, int(port))
    with socket.create_connection(address, timeout=3) as active:
        send(active, '1\nCREATE TABLE users (id INT);')
        assert receive(active).startswith('1\n200\n')
        send(active, '2\nSAVE;')
        assert read_exact(barrier, 1) == b'R'
        with socket.create_connection(address, timeout=3) as lost:
            send(lost, '3\nINSERT INTO users VALUES (42);')
            # Only a complete request buffered behind the parked owner counts.
            assert read_exact(barrier, 1) == b'Q'
            lost.shutdown(socket.SHUT_RDWR)
        assert not snapshot.exists()
        barrier.sendall(b'G')
        assert receive(active) == '2\n200\nDatabase saved.'
        send(active, '4\nSELECT * FROM users;')
        assert receive(active) == '4\n200\nid\n42\n1 rows returned.'
        # The snapshot predates the insert: LOAD must remove that exact row.
        send(active, '5\nLOAD;')
        assert receive(active) == '5\n200\nDatabase loaded.'
        send(active, '6\nSELECT * FROM users;')
        assert receive(active) == '6\n200\nid\n0 rows returned.'
    child.send_signal(signal.SIGINT)
    stdout, stderr = child.communicate(timeout=3)
    assert child.returncode == 0 and stdout == b'' and stderr == b'async RC audit passed\n', (stdout, stderr)


def stalled_save(child, barrier, snapshot):
    endpoints = dict(child.stdout.readline().decode().strip().split() for _ in range(2))
    host, port = endpoints['TCP'].split(':')
    assert host == '127.0.0.1'
    with socket.create_connection((host, int(port)), timeout=4) as active:
        send(active, '1\nCREATE TABLE users (id INT);')
        assert receive(active).startswith('1\n200\n')
        send(active, '2\nSAVE;')
        assert read_exact(barrier, 1) == b'R'
        child.send_signal(signal.SIGINT)
        # Listener grace expired. The owner must continue reporting until
        # publication, without killing the worker or releasing the snapshot.
        assert not active.recv(1)
        reports = b''
        pattern = rb'shutdown cleanup pending: task #(\d+) resource=storage last progress=turn (\d+)'
        for _ in range(32):
            assert select.select([child.stdout], [], [], 3)[0], reports
            part = os.read(child.stdout.fileno(), 4096)
            assert part and not snapshot.exists() and child.poll() is None
            reports += part
            matches = re.findall(pattern, reports)
            if len(matches) >= 2:
                assert matches[0][0] == matches[1][0] and int(matches[0][0]) > 0
                assert int(matches[1][1]) >= int(matches[0][1]) > 0
                break
        else:
            raise AssertionError(reports)
        barrier.sendall(b'G')
    _, stderr = child.communicate(timeout=3)
    assert child.returncode == 0 and snapshot.is_file() and stderr == b'async RC audit passed\n', stderr


def fail_listener(child, barrier, snapshot):
    endpoints = dict(child.stdout.readline().decode().strip().split() for _ in range(2))
    host, port = endpoints['TCP'].split(':')
    web = urlsplit(endpoints['HTTP'])
    assert host == web.hostname == '127.0.0.1'
    address = (host, int(port))
    with socket.create_connection(address, timeout=3) as active, \
            socket.create_connection(address, timeout=3) as queued:
        send(active, '1\nCREATE TABLE users (id INT);')
        assert receive(active).startswith('1\n200\n')
        send(active, '2\nSAVE;')
        assert read_exact(barrier, 1) == b'R'
        send(queued, '3\nSAVE;')
        assert read_exact(barrier, 1) == b'Q'
        # Trigger the next accept only after the second SAVE is queued.
        with socket.create_connection((host, web.port), timeout=3):
            assert read_exact(barrier, 1) == b'F'
            assert not active.recv(1) and not queued.recv(1)
        barrier.sendall(b'G')
        assert read_exact(barrier, 1) == b'R', 'admitted SAVE discarded on listener failure'
        barrier.sendall(b'G')
    stdout, stderr = child.communicate(timeout=3)
    assert child.returncode == 1 and stdout == b'' and snapshot.is_file(), (stdout, stderr)
    assert b'TcpAcceptError' in stderr and stderr.endswith(b'async RC audit passed\n'), stderr


def scenario(directory, check):
    snapshot = Path(directory) / (check.__name__ + '.odb')
    supervisor, worker = socket.socketpair()
    with supervisor, worker:
        supervisor.settimeout(3)
        config = dict(os.environ, OPAL_SAVE_BARRIER=str(worker.fileno()), OPAL_DRAIN_CASE=check.__name__)
        with subprocess.Popen(['target/program', '--serve', snapshot], stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, env=config, pass_fds=(worker.fileno(),)) as child:
            worker.close()
            try:
                check(child, supervisor, snapshot)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()


with tempfile.TemporaryDirectory() as directory:
    scenario(directory, disconnect)
    print('Database: admitted INSERT disconnected before commit, published once after SAVE, absent after LOAD')
    scenario(directory, drain)
    print('Database: blocked SAVE drained and post-seal HTTP request rejected before publication')
    scenario(directory, stalled_save)
    print('Database: stalled SAVE reported twice after listener grace and joined before exit')
    scenario(directory, fail_listener)
    print('Database: listener failure preserved both admitted saves and the original error')
