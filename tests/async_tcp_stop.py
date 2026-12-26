"""An intentional SIGINT seals both a pending accept and an idle request."""
import signal
import socket
import subprocess


with subprocess.Popen(['target/program'], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
    try:
        address = child.stdout.readline().decode().strip()
        host, port = address.split(':')
        assert host == '127.0.0.1'
        with socket.create_connection((host, int(port)), timeout=5) as peer:
            assert child.stdout.readline() == b'accepted\n'
            child.send_signal(signal.SIGINT)
            output, errors = child.communicate(timeout=6)
            assert child.returncode == 0, errors[:1000]
            assert output == b'sealed\n', (output, errors[:1000])
            assert errors.count(b'async RC audit passed') == 1, errors[:1000]
            assert not peer.recv(1)
        print('TCP shutdown: repeated seal, idle read EOF and pending accept drained')
    finally:
        if child.poll() is None:
            child.kill()
