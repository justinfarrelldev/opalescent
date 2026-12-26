#!/usr/bin/env python3
"""Feed input only once the preceding idle read has stopped and joined."""
import os
from pathlib import Path
import select
import subprocess


root = Path(__file__).resolve().parents[1]
project = root / 'test-projects' / 'async-input'
compiler = os.environ.get('OPAL_COMPILER', root / 'target/debug/opalescent')
subprocess.run([compiler, 'build'], cwd=project, check=True, timeout=30)


def exercise(data, expected):
    with subprocess.Popen([project / 'target/program'], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            assert select.select([child.stdout], [], [], 5)[0], 'idle read did not join'
            first = child.stdout.readline()
            assert first == b'TimeoutError\n', first
            output, errors = child.communicate(data, timeout=10)
            assert child.returncode == 0 and not errors, (child.returncode, errors)
            assert output == expected + b'StandardInputReadError\n', output[:120]
        finally:
            if child.poll() is None:
                child.kill()


exercise('Café\r\n\nfinal'.encode(), 'line: Café\nline: \nline: final\n'.encode())
exercise(b'', b'')
exercise(b'bad\xff\nnext\n', b'InvalidInputLineError\nline: next\n')
exercise(b'bad\0tail\n', b'InvalidInputLineError\n')
exercise(b'x' * 65536 + b'\n', b'line: ' + b'x' * 65536 + b'\n')
exercise(b'x' * 65537 + b'\nSAVE;\n', b'InvalidInputLineError\nline: SAVE;\n')
print('Input: joined timeout, UTF-8, CRLF, blank, EOF, malformed and byte limits passed')
