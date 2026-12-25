"""Isolated Linux desktop locality provider. Only a coarse result leaves this process."""
import json
import math
import os
from pathlib import Path
import pwd
import signal
import socket
import subprocess
import sys
import time


stopping = False


def stop(_signal, _frame):
    # Do not raise here: cancellation can race Popen before we own the PID.
    global stopping
    stopping = True


def dialog(command):
    if stopping:
        return False
    with subprocess.Popen(command) as child:
        deadline = time.monotonic() + 10
        while not stopping and time.monotonic() < deadline:
            try:
                return child.wait(timeout=.05) == 0 and not stopping
            except subprocess.TimeoutExpired:
                pass
        child.kill()
        child.wait()
        return False


# The catalog is local. Never send a fix out for reverse geocoding.
def resolve(ask, fix, catalog):
    if stopping or not ask() or stopping:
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


def windows_fix(line):
    words = line.split()
    if len(words) != 3 or words[0] not in ('Satellite', 'WiFi', 'Cellular'):
        return None
    return float(words[1]), float(words[2])


# Use Windows Location Services on WSL. No geocoding API or fallback to IP.
# Fixed commands only; recipient text is supplied separately as data.
SHELL = '/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe'
POSITION = r'''
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Devices.Geolocation.Geolocator,Windows.Devices.Geolocation,ContentType=WindowsRuntime]
$locator = New-Object Windows.Devices.Geolocation.Geolocator
$operation = $locator.GetGeopositionAsync([TimeSpan]::FromMinutes(2), [TimeSpan]::FromSeconds(4))
$type = [Windows.Devices.Geolocation.Geoposition,Windows.Devices.Geolocation,ContentType=WindowsRuntime]
$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
} | Select-Object -First 1
$task = $asTask.MakeGenericMethod($type).Invoke($null, @($operation))
if (-not $task.Wait(4500)) { $operation.Cancel(); exit 1 }
$fix = $task.Result.Coordinate
$p = $fix.Point.Position
[Console]::WriteLine([string]::Format([cultureinfo]::InvariantCulture, '{0} {1} {2}', $fix.PositionSource, $p.Latitude, $p.Longitude))
'''


def powershell(script):
    # Killing a WSL relay does not join the Windows process. Both Windows
    # operations carry their own timeout; wait for actual process exit even
    # after cancellation, then discard its result instead of starting more work.
    if stopping:
        return ''
    output = subprocess.check_output([SHELL, '-NoProfile', '-NonInteractive', '-Command', script],
                                     stderr=subprocess.DEVNULL)
    return '' if stopping else output.decode('ascii').strip()


def desktop(recipient):
    if not recipient or any(c not in 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-' for c in recipient):
        return 'unsupported'
    home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    path = home / '.local/share/opalescent/cities15000.txt'
    if not path.is_file():
        path = Path('/usr/share/geonames/cities15000.txt')
    if not path.is_file():
        return 'unsupported'
    question = 'Allow device location and share the nearest city with ' + recipient + '?'
    if 'microsoft' in os.uname().release.lower() and os.path.isfile(SHELL):
        def ask():
            # Only ASCII DNS labels are accepted by the runtime. Quote again
            # here so changing the display text cannot change the command.
            text = question.replace("'", "''")
            return powershell("(New-Object -ComObject WScript.Shell).Popup('" + text +
                              "', 8, 'Location permission', 292)") == '6'

        def locate():
            return windows_fix(powershell(POSITION))
    elif os.path.isfile('/usr/bin/zenity') and (os.getenv('DISPLAY') or os.getenv('WAYLAND_DISPLAY')):
        def ask():
            return dialog(['/usr/bin/zenity', '--question', '--no-markup', '--timeout=8',
                           '--default-cancel', '--text', question])
        locate = gps
    else:
        return 'unsupported'

    def catalog():
        with path.open(encoding='utf8') as cities:
            yield from cities
    return resolve(ask, locate, catalog)


if __name__ == '__main__':
    signal.signal(signal.SIGTERM, stop)
    try:
        answer = desktop(sys.argv[1])
    except (ValueError, OSError, subprocess.SubprocessError, KeyError, TypeError):
        answer = 'unavailable'
    sys.stdout.buffer.write(answer.encode('utf8'))
