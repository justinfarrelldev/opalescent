#!/usr/bin/env python3
"""Verify that a rejected line does not turn into a dirty-session EOF."""
from pathlib import Path
import subprocess
import sys
import tempfile

program = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as workspace:
    snapshot = Path(workspace) / 'dirty.odb'

    def session(commands):
        result = subprocess.run([program, snapshot], input=commands, timeout=10,
                                capture_output=True, check=True)
        audit = b'async RC audit passed\n' if '--audit' in sys.argv else b''
        assert result.stderr == audit, result.stderr[:1000]
        return result.stdout

    transcript = session(b'CREATE TABLE tasks (id INT);\n' + b'x' * 65537 + b'\nSAVE;\n')
    assert b'Invalid input line' in transcript and b'Database saved.' in transcript, transcript[:400]
    assert b'Tables: tasks' in session(b'SHOW TABLES;\n')
    print('Rejected line preserved dirty state, explicit SAVE and restart passed')
