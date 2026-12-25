"""Synthetic device fixes only. Never opens a dialog, GPS device or socket."""
import importlib.util
from pathlib import Path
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

    def test_wait_for_windows_dialog_acknowledgment(self):
        events = []

        def relay(*args, **options):
            self.assertNotIn('timeout', options)
            device.stop(None, None)
            events.append('dialog closed')
            return b'6'

        with patch.object(device, 'stopping', False), patch.object(device.subprocess, 'check_output', relay):
            result = device.resolve(lambda: device.powershell('prompt') == '6',
                                    lambda: self.fail('location after stop'), lambda: [])
            self.assertEqual(result, 'denied')
            self.assertEqual(events, ['dialog closed'])
            self.assertEqual(device.powershell('locate'), '')
            self.assertEqual(events, ['dialog closed'])

    def test_no_guess(self):
        for source in ('IPAddress', 'Unknown', 'Default', 'Obfuscated'):
            self.assertIsNone(device.windows_fix(f'{source} 28.54 -81.38'))
        self.assertEqual(device.windows_fix('Satellite 28.54 -81.38'), (28.54, -81.38))
        self.assertIsNone(device.gps_fix({'class': 'TPV', 'mode': 1, 'lat': 12, 'lon': 34}))
        self.assertEqual(device.gps_fix({'class': 'TPV', 'mode': 3, 'lat': 12, 'lon': 34}), (12, 34))


if __name__ == '__main__':
    unittest.main()
