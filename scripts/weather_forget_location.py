"""Revoke wttr.in grants for all installed copies of the weather greeting."""
import os
from pathlib import Path
import pwd
import re


def revoke():
    # Match the device provider even if a launcher has changed HOME.
    directory = Path(pwd.getpwuid(os.getuid()).pw_dir) / '.opalescent-location'
    try:
        folder = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    except FileNotFoundError:
        return 0
    try:
        if os.fstat(folder).st_uid != os.getuid():
            raise PermissionError('The location profile belongs to another account.')
        removed = 0
        for name in os.listdir(folder):
            if re.fullmatch(r'wttr\.in-[0-9a-f]{64}\.allow', name):
                os.unlink(name, dir_fd=folder)
                removed += 1
        return removed
    finally:
        os.close(folder)


if __name__ == '__main__':
    print(f'Removed {revoke()} saved wttr.in permission(s).')
