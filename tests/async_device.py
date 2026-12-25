"""Synthetic device fixes only. Never opens a dialog, GPS device or socket."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

source = Path(__file__).resolve().parents[1] / 'runtime/opal_device.py'
spec = importlib.util.spec_from_file_location('device', source)
device = importlib.util.module_from_spec(spec)
spec.loader.exec_module(device)


class Device(unittest.TestCase):
    def test_disclosure(self):
        def forbidden():
            self.fail('location accessed before consent')
        self.assertEqual(device.resolve(lambda: False, forbidden, forbidden), 'denied')
        self.assertEqual(device.resolve(lambda: True, lambda: None, forbidden), 'unavailable')
        rows = ['1\tOslo\t\t\t59.9\t10.7\tP\tPPLC\tNO\t\t03\n',
                '2\tOrlando\t\t\t28.54\t-81.38\tP\tPPLA\tUS\t\tFL\n']
        self.assertEqual(device.resolve(lambda: True, lambda: (28.53, -81.4), lambda: rows),
                         'ready\tOrlando\tFL')
        self.assertEqual(device.resolve(lambda: True, lambda: (59.9, 10.7), lambda: rows),
                         'ready\tOslo\t')
        self.assertEqual(device.resolve(lambda: True, lambda: (0, 0), lambda: rows), 'unavailable')

    def test_saved_consent_is_private_scoped_and_fails_closed(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(device.os.path, 'isfile', return_value=True), \
                patch.dict(device.os.environ, DISPLAY=':fixture'), patch.object(device, 'dialog') as prompt:
            home = Path(directory)
            prompt.return_value = 'Always allow'
            self.assertTrue(device.consent(home, 'wttr.in'))
            grant = next((home / '.opalescent-location').iterdir())
            self.assertEqual(grant.stat().st_mode & 0o777, 0o600)
            self.assertEqual(grant.read_text(), 'allow-v1 ' + grant.name + '\n')
            prompt.return_value = 'Deny'
            self.assertTrue(device.consent(home, 'wttr.in'))
            self.assertFalse(device.consent(home, 'different.invalid'))
            grant.chmod(0o644)
            self.assertFalse(device.consent(home, 'wttr.in'))
            grant.chmod(0o600)
            other = grant.rename(home / 'other')
            grant.symlink_to(other)
            self.assertFalse(device.consent(home, 'wttr.in'))
            grant.unlink()
            grant.write_text('allow-v1 corrupt')
            grant.chmod(0o600)
            self.assertFalse(device.consent(home, 'wttr.in'))

    def test_reports_unsaved_permission(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(device.os.path, 'isfile', return_value=True), \
                patch.dict(device.os.environ, DISPLAY=':fixture'), patch.object(device, 'dialog') as prompt:
            home = Path(directory)
            (home / '.opalescent-location').write_text('not a directory')
            prompt.side_effect = ['Always allow', '', 'Deny']
            self.assertTrue(device.consent(home, 'wttr.in'))
            self.assertEqual(prompt.call_count, 2)
            self.assertIn('not saved', ' '.join(prompt.call_args.args[0]))
            self.assertFalse(device.consent(home, 'wttr.in'))

    def test_dialog_requires_success_and_exact_choice(self):
        self.assertEqual(device.dialog(['/usr/bin/printf', 'Always allow\\n']), 'Always allow')
        self.assertEqual(device.dialog(['/usr/bin/false']), '')

    def test_wsl_never_launches_an_unbounded_windows_relay(self):
        with patch.object(device.os, 'uname') as host, patch.object(Path, 'is_file', return_value=True), \
                patch.object(device, 'permission', return_value=False), \
                patch.object(device.os.path, 'isfile', side_effect=lambda name: name.endswith('.exe')), \
                patch.object(device.subprocess, 'Popen', side_effect=AssertionError('started a relay')):
            host.return_value.release = 'microsoft-standard-WSL2'
            self.assertEqual(device.desktop('wttr.in'), 'unsupported')

    def test_no_guess(self):
        self.assertIsNone(device.gps_fix({'class': 'TPV', 'mode': 1, 'lat': 12, 'lon': 34}))
        self.assertEqual(device.gps_fix({'class': 'TPV', 'mode': 3, 'lat': 12, 'lon': 34}), (12, 34))


if __name__ == '__main__':
    unittest.main()
