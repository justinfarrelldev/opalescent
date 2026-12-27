"""Opt-in POSIX presentation check. Uses a private PTY and no network."""
import fcntl
import os
from pathlib import Path
import select
import signal
import struct
import subprocess
import termios
import time

PROGRAM = Path(__file__).resolve().parents[1] / 'test-projects/weather-greeting/target/program'
HOME = b'\x1b[H'
ENTER = b'\x1b[?1049h'
LEAVE = b'\x1b[?1049l'


def resize(fd, width, height):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', height, width, 0, 0))


def play(*args, interrupt=False, fallback=None, resized=(42, 11)):
    master, slave = os.openpty()
    initial = termios.tcgetattr(slave)
    if args:
        initial[1] &= ~termios.ONLCR
        termios.tcsetattr(slave, termios.TCSANOW, initial)
    resize(slave, 54, 15)
    os.write(slave, b'prefix')
    assert os.read(master, 6) == b'prefix'
    output = bytearray()
    child = subprocess.Popen([PROGRAM, 'rain', 'Orlando', *args], stdout=slave,
                             env=dict(os.environ, TERM='xterm'))
    try:
        deadline = time.monotonic() + 10
        changed = False
        while not (output.endswith(b'\n') if fallback else LEAVE in output):
            remaining = deadline - time.monotonic()
            assert remaining > 0 and select.select([master], [], [], remaining)[0], 'stalled animation'
            data = os.read(master, 65536)
            assert data
            output.extend(data)
            if interrupt and not changed and ENTER in output:
                child.send_signal(signal.SIGINT)
                changed = True
                assert child.wait(timeout=2) == 0, 'interrupt bypassed structured cleanup'
            if fallback and not changed and HOME in output:
                resize(slave, *fallback)
                changed = True
            if not changed and output.count(HOME) >= (2 if args else 10):
                resize(slave, *resized)
                changed = True
        assert child.wait(timeout=2) == 0
        while select.select([master], [], [], 0)[0]:
            output.extend(os.read(master, 65536))
        assert termios.tcgetattr(slave) == initial
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
        os.close(master)
        os.close(slave)
    assert output.startswith(ENTER) and output.count(LEAVE) == 1
    if fallback:
        assert b'Have a lovely' in output.split(LEAVE)[1]
        return []
    animation, retained = output.split(LEAVE)
    if interrupt:
        assert not retained
        return []
    assert output.startswith(ENTER + HOME)
    grids = animation[len(ENTER):].split(HOME)[1:]
    final = grids[-1].replace(b'\x1b[E', b'\n')
    # The adapter supplies CR for terminals with ONLCR disabled. A normal
    # PTY may add another CR before LF; both return to the same column.
    assert retained.startswith(b'\r'), 'first row could wrap at the restored cursor'
    assert retained.replace(b'\r\r\n', b'\n').replace(b'\r\n', b'\n') == b'\n' + final + b'\n', 'last frame lost from scrollback'
    assert b'PREVIEW' in final and b'Orlando' in final and b'rain' in final
    assert b'\x1b' not in retained
    if args:
        assert b'\n' not in animation, 'bare LF cannot position rows with ONLCR off'
    return [grid.replace(b'\x1b[E', b'\n').decode().splitlines() for grid in grids]


scenes = set()
for name in ('clear', 'partly cloudy', 'overcast', 'rain', 'thunder', 'snow', 'fog', 'neutral'):
    grid = subprocess.check_output([PROGRAM, name, 'Orlando', '--snapshot'], timeout=5)
    assert len(grid.splitlines()) == 15 and all(len(row) == 54 for row in grid.splitlines())
    assert b'\x1b' not in grid and b'Orlando' in grid and b'PREVIEW' in grid
    scenes.add(grid)
assert len(scenes) == 8
plain = subprocess.check_output([PROGRAM, 'rain', 'bad\x1b[2J'], timeout=5)
assert len(plain.splitlines()) == 1 and b'\x1b' not in plain and b'bad' not in plain
play(interrupt=True)
play(fallback=(400, 30))
play(fallback=(20, 3))
frames = play()
assert len(frames) >= 25 and len(frames[0]) == 15 and len(frames[-1]) == 11
assert frames[0][6].strip() == '.-.' and '/' in ''.join(frames[-1])
for rows in frames:
    width = {15: 54, 11: 42}[len(rows)]
    assert all(len(row) == width for row in rows)
    left = (width - 7) // 2
    assert any(row[left:left + 7] in ('(___._)', '(_.___)') for row in rows)
short = play('--reduced-motion', resized=(72, 4))[-1]
assert len(short) == 4 and all(len(row) == 72 for row in short)
assert 'PREVIEW' in short[0] and 'Orlando' in short[0]
assert any('(___._)' in row or '(_.___)' in row for row in short[1:])
stills = play('--reduced-motion')
assert [len(rows) for rows in stills] == [15, 15, 11]
assert '/' in ''.join(stills[-1])
# The first frame at the new size must preserve the previous bob and contours.
change = next(i for i, rows in enumerate(frames) if len(rows) == 11)
for old, new in zip(frames[change - 1][5:10], frames[change][3:8]):
    assert old[23:30] == new[17:24], 'resize advanced the cloud phase'
print(f'{len(frames)} frames, resize, eight skies, reduced motion, plain output and restoration passed')
