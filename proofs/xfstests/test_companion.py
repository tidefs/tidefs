# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the marker the VM consumes: failure to observe is not a mismatch."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def test(script):
    with tempfile.TemporaryDirectory() as work:
        w = Path(work)
        runner = w/'tidefs-check-companion'
        shutil.copy(script, runner)
        d = w/'generic'; d.mkdir()
        scratch = w/'test-dir'; scratch.mkdir()
        for row, name in [('001','copies'),('002','links'),('004','tmpfile')]:
            base = d/row
            report = base.with_suffix('.companion')
            helper = w/('tidefs-observe-'+name)
            def check(want):
                proc = subprocess.run([runner,report], capture_output=True)
                if proc.returncode != want: raise AssertionError((row,want,proc.returncode,proc.stderr))
            def capture():
                subprocess.run([runner,'capture',name,base,scratch],check=True)
            capture(); check(2)  # absent executable
            for rc,status in [(0,0),(42,1),(3,2)]:
                helper.write_text('#!/bin/sh\nexit %d\n' % rc)
                helper.chmod(0o755)
                capture(); check(status)
            for broken in [b'',b'wrong match\n',(name+' match').encode(),(name+' match\n'+name+' mismatch\n').encode()]:
                report.write_bytes(broken); check(2)
    print('generic/001,002,004: missing helper, wrong-row, partial and duplicate companion outcomes cannot earn a pass')

if __name__ == '__main__':
    test(sys.argv[1])
