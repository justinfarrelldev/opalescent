"""Check the real output descriptor without depending on a human terminal."""
import fcntl
import os
from pathlib import Path
import struct
import subprocess
import termios

ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT / 'test-projects/async-viewport'
COMPILER = Path(os.environ.get('OPAL_COMPILER', ROOT / 'target/debug/opalescent')).resolve()
subprocess.run([COMPILER, 'build'], cwd=PROJECT, check=True, timeout=30)
program = PROJECT / 'target/program'
assert subprocess.check_output([program], timeout=5) == b'0x0\n'
master, slave = os.openpty()
try:
    original = termios.tcgetattr(slave)
    for term, rows, columns, expected in [
        ('xterm', 19, 62, b'62x19'), ('xterm', 7, 9, b'9x7'),
        ('dumb', 19, 62, b'0x0'), ('xterm', 0, 62, b'0x0'),
    ]:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0))
        subprocess.run([program], stdout=slave, env=dict(os.environ, TERM=term),
                       check=True, timeout=5)
        os.set_blocking(master, False)
        assert os.read(master, 80).strip() == expected
        assert termios.tcgetattr(slave) == original
finally:
    os.close(slave)
    os.close(master)
