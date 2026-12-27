"""Require the offline HTTP cases to leave a real loopback listener untouched."""
import os
from pathlib import Path
import socket
import subprocess


def check_no_accepts(compiler, project, behavior):
    # Listen before starting the worker and keep its queue open until the
    # worker is joined. Even a connection that sends no request can be accepted.
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        result = subprocess.run(
            [compiler, 'test', '--root', project, '--jobs', '1', '--filter', behavior],
            env=dict(os.environ, OPAL_TEST_HTTP_OFFLINE_PORT=str(listener.getsockname()[1]),
                     NO_PROXY='127.0.0.1', no_proxy='127.0.0.1'),
            capture_output=True, text=True, timeout=45,
        )
        listener.setblocking(False)
        try:
            connection, peer = listener.accept()
        except BlockingIOError:
            pass
        else:
            connection.close()
            raise AssertionError(f'{behavior}: accepted an unexpected TCP connection from {peer}')
        assert result.returncode == 0, result.stdout + result.stderr
        print(f'{behavior}: zero accepts')


if __name__ == '__main__':
    root = Path(__file__).resolve().parents[1]
    compiler = Path(os.getenv('OPAL_COMPILER', root / 'target/debug/opalescent')).resolve()
    project = root / 'test-projects/async-http-offline'
    for behavior in ('buffered request', 'stream acquisition'):
        check_no_accepts(compiler, project, behavior)
