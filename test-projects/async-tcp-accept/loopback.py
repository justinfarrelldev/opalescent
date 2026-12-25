"""Each new client waits for EOF on the previous item, without sleeps."""
from pathlib import Path
import select
import socket
import subprocess
import sys

stop = int(sys.argv[2]) if sys.argv[1:2] == ['--audit'] else 0

with subprocess.Popen([Path(__file__).parent.resolve() / 'target/program'], stdout=subprocess.PIPE) as process:
    try:
        assert select.select([process.stdout], [], [], 5)[0], 'listener did not announce its port'
        host, port = process.stdout.readline().decode().strip().split(':')
        assert host == '127.0.0.1' and 0 < int(port) <= 65535
        for edge in ('continue', 'break', 'return')[:stop or 3]:
            with socket.create_connection((host, int(port)), timeout=5) as client:
                assert client.recv(1) == b'', edge
        assert process.wait(timeout=5) == (1 if stop else 0)
    finally:
        if process.poll() is None:
            process.kill()
