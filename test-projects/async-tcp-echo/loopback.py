"""Binary echo crosses several short reads, followed by a temporary write."""
from pathlib import Path
import select
import socket
import subprocess

with subprocess.Popen([Path(__file__).resolve().parent / 'target/program'], stdout=subprocess.PIPE) as process:
    try:
        assert select.select([process.stdout], [], [], 5)[0]
        host, port = process.stdout.readline().decode().strip().split(':')
        assert host == '127.0.0.1' and 0 < int(port) <= 65535
        with socket.create_connection((host, int(port)), timeout=5) as client:
            payload = b'\xff\x00\xc3\xab\x01'
            client.sendall(payload)
            client.shutdown(socket.SHUT_WR)
            with client.makefile('rb') as reply:
                assert reply.read(11) == payload + b'done\n'
        assert process.wait(timeout=5) == 0
    finally:
        if process.poll() is None:
            process.kill()
