"""Isolated Linux desktop locality provider. Only a coarse result leaves this process."""
import hashlib
import json
import math
import os
from pathlib import Path
import pwd
import signal
import socket
import stat
import subprocess
import sys
import time


stopping = False


def stop(_signal, _frame):
    # Do not raise here: cancellation can race Popen before we own the PID.
    global stopping
    stopping = True


def dialog(command):
    # Only this scope owns a descendant. Everywhere else SIGTERM must stop
    # the helper even inside a blocking filesystem or name-service call.
    previous = signal.signal(signal.SIGTERM, stop)
    try:
        if stopping:
            return ''
        with subprocess.Popen(command, stdout=subprocess.PIPE) as child:
            deadline = time.monotonic() + 10
            while not stopping and time.monotonic() < deadline:
                try:
                    output, _ = child.communicate(timeout=.05)
                    if stopping or child.returncode:
                        return ''
                    return output.decode('utf8').strip()
                except subprocess.TimeoutExpired:
                    pass
            child.kill()
            child.wait()
            return ''
    finally:
        signal.signal(signal.SIGTERM, previous)


# The catalog is local. Never send a fix out for reverse geocoding.
def resolve(ask, fix, catalog):
    approved = False if stopping else ask()
    if approved is None:
        return 'unsupported'
    if not approved or stopping:
        return 'denied'
    point = fix()
    if stopping or point is None:
        return 'unavailable'
    lat, lon = point
    if not (-90 <= lat <= 90 and -180 <= lon <= 180):
        return 'unavailable'
    best = math.sin(30 / (2 * 6371)) ** 2  # Do not guess a city over 30 km away.
    result = 'unavailable'
    for line in catalog():
        if stopping:
            return 'unavailable'
        fields = line.rstrip('\r\n').split('\t')
        if len(fields) < 11 or fields[6] != 'P':
            continue
        y, x = float(fields[4]), float(fields[5])
        if abs(lat - y) > 1:
            continue
        distance = (math.sin(math.radians(lat - y) / 2) ** 2 +
                    math.cos(math.radians(lat)) * math.cos(math.radians(y)) *
                    math.sin(math.radians(lon - x) / 2) ** 2)
        if distance < best:
            region = fields[10] if fields[8] in ('US', 'CA') and fields[10].isalpha() else ''
            result = 'ready\t' + fields[1] + '\t' + region
            best = distance
    return result


def gps_fix(message):
    if message.get('class') == 'TPV' and message.get('mode', 0) in (2, 3):
        if 'lat' in message and 'lon' in message:
            return message['lat'], message['lon']
    return None


def gps():
    # Only the local GPS daemon, never an IP geolocation service.
    deadline = time.monotonic() + 4
    with socket.create_connection(('127.0.0.1', 2947), timeout=1) as connection:
        connection.sendall(b'?WATCH={"enable":true,"json":true};\n')
        pending = b''
        # Check the absolute budget between receives, even if the daemon
        # keeps sending fragments without a line terminator.
        for _ in range(64):
            remaining = deadline - time.monotonic()
            if stopping or remaining <= 0:
                break
            connection.settimeout(remaining)
            chunk = connection.recv(4096)
            if not chunk:
                break
            pending += chunk
            while b'\n' in pending:
                line, pending = pending.split(b'\n', 1)
                point = gps_fix(json.loads(line))
                if point is not None:
                    return point
            if len(pending) > 16384:
                break
    return None


def application_key(recipient):
    # Bind permission to the running program, not argv[0], the interpreter,
    # a mutable pathname alone, or another program naming the same service.
    executable = Path('/proc') / str(os.getppid()) / 'exe'
    location = os.readlink(executable)
    digest = hashlib.sha256(os.fsencode(location) + b'\0')
    with executable.open('rb') as binary:
        for chunk in iter(lambda: binary.read(65536), b''):
            digest.update(chunk)
    return recipient + '-' + digest.hexdigest() + '.allow'


def permission(home, name, save=False):
    directory = home / '.opalescent-location'
    if save:
        directory.mkdir(mode=0o700, exist_ok=True)
    folder = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(folder)
        if info.st_uid != os.getuid() or info.st_mode & 0o077:
            return False
        flags = os.O_NONBLOCK | os.O_NOFOLLOW
        flags |= os.O_CREAT | os.O_EXCL | os.O_WRONLY if save else os.O_RDONLY
        fd = os.open(name, flags, 0o600, dir_fd=folder)
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
                return False
            marker = ('allow-v1 ' + name + '\n').encode('ascii')
            if save:
                return os.write(fd, marker) == len(marker)
            return os.read(fd, len(marker) + 1) == marker
        finally:
            os.close(fd)
    finally:
        os.close(folder)


def consent(home, recipient):
    name = None
    try:
        name = application_key(recipient)
        if permission(home, name):
            return True
    except OSError:
        pass  # An unreadable profile is never an implicit grant.
    if not os.path.isfile('/usr/bin/zenity') or not (os.getenv('DISPLAY') or os.getenv('WAYLAND_DISPLAY')):
        return None
    question = ('Allow device location and share the nearest city with ' + recipient + '?\n'
                'Always allow applies to this program and service until revoked.')
    choices = ['TRUE', 'Deny', 'FALSE', 'Allow once']
    if name:
        choices.extend(['FALSE', 'Always allow'])
    choice = dialog(['/usr/bin/zenity', '--list', '--radiolist', '--no-markup', '--timeout=8',
                     '--text', question, '--column=Select', '--column=Permission', '--print-column=2',
                     *choices])
    if stopping:
        return False
    if choice == 'Always allow' and name:
        try:
            saved = permission(home, name, save=True)
        except OSError:
            saved = False
        if not saved and not stopping:
            dialog(['/usr/bin/zenity', '--warning', '--timeout=4', '--text',
                    'Location permission was not saved. Access applies only to this launch.'])
        return True
    return choice == 'Allow once'


def desktop(recipient):
    if not recipient or any(c not in 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-' for c in recipient):
        return 'unsupported'
    home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    path = home / '.local/share/opalescent/cities15000.txt'
    if not path.is_file():
        path = Path('/usr/share/geonames/cities15000.txt')
    if not path.is_file():
        return 'unsupported'

    def ask():
        return consent(home, recipient)

    def catalog():
        with path.open(encoding='utf8') as cities:
            yield from cities
    return resolve(ask, gps, catalog)


if __name__ == '__main__':
    try:
        answer = desktop(sys.argv[1])
    except (ValueError, OSError, subprocess.SubprocessError, KeyError, TypeError):
        answer = 'unavailable'
    sys.stdout.buffer.write(answer.encode('utf8'))
