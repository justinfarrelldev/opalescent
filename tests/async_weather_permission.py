"""Synthetic desktop for the separately linked startup fixture only."""
from types import SimpleNamespace

home = Path.cwd() / 'profile'
city_file = home / '.local/share/opalescent/cities15000.txt'
city_file.parent.mkdir(parents=True, exist_ok=True)
city_file.write_text('1\tOrlando\t\t\t28.54\t-81.38\tP\tPPLA\tUS\t\tFL\n')
pwd.getpwuid = lambda uid: SimpleNamespace(pw_dir=str(home))
os.environ['DISPLAY'] = ':fixture'
os.path.isfile = lambda name: name == '/usr/bin/zenity'


def synthetic_dialog(command):
    assert 'wttr.in' in ' '.join(command)
    with Path('dialogs').open('a') as output:
        output.write('asked\n')
    return os.environ['FIXTURE_CHOICE']


def synthetic_gps():
    with Path('fixes').open('a') as output:
        output.write('located\n')
    return 28.54, -81.38


dialog = synthetic_dialog
gps = synthetic_gps
sys.stdout.buffer.write(desktop(sys.argv[1]).encode('utf8'))
