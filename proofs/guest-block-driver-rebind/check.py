#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the ordered trace and exercise the host runner with captured-style serial output."""
import os
from pathlib import Path
import re
import socket
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
probe = here.parents[1] / 'validation/guest-block/probe.sh'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    (w / 'Rebind.v').write_bytes((here / 'Rebind.v').read_bytes())
    sp.run(['rocq', 'compile', '-q', '-output-directory', '.', 'Rebind.v'], cwd=w, check=True)
    audit = sp.check_output(['rocq', 'check', '-silent', '-o', 'Rebind'], cwd=w, stderr=sp.STDOUT, text=True)
    if audit.count(': <none>') != 4 or '* Axioms: <none>' not in audit:
        raise ValueError(audit)
    emitted = re.fullmatch(r'\s*= "([^"\n]+)"\s*: string\s*', (w / 'expected.out').read_text())
    actual = re.search(r'^expected="([^"\n]*(?:\n[^"\n]*)*)"$', probe.read_text(), re.M)
    if not emitted or not actual or actual[1].splitlines() != emitted[1].split('|'):
        raise ValueError('Host expected trace differs from the checked model')

    # Replace the QEMU invocation, not the serial filter, argument checks or verdict.
    fake = w / 'timeout'
    fake.write_text('#!/bin/sh\ncat transcript\nexit "$QEMU_STATUS"\n')
    fake.chmod(0o755)
    for name in ['kernel', 'initrd']:
        (w / name).touch()
    digest, serial = 'a' * 64, 'b' * 20
    fields = f'sectors=256 block=4096 ro=1 size_max=4096 seg_max=32 sha256={digest} serial={serial}'
    good = [line.replace('$fields', fields) for line in emitted[1].split('|')]
    # AF_UNIX pathname length can be smaller than the system temporary path.
    previous = Path.cwd()
    try:
        os.chdir(w)
        with socket.socket(socket.AF_UNIX) as sock:
            sock.bind('disk.sock')
            def check(lines, passed, expected_serial=True, rc=0):
                (w / 'transcript').write_bytes(('boot diagnostics\r\n' + '\r\n'.join(lines) + '\r\n').encode())
                result = sp.run([str(probe), 'kernel', 'initrd', 'disk.sock', '256', digest,
                                 *([serial] if expected_serial else [])], cwd=w, capture_output=True,
                                env={**os.environ, 'PATH': str(w) + os.pathsep + os.environ['PATH'], 'QEMU_STATUS': str(rc)})
                if (result.returncode == 0) != passed:
                    raise ValueError((lines, expected_serial, rc, result.returncode, result.stderr))
            check(good, True)
            check(good, False, rc=1)
            check([good[0], good[2], good[3]], False)
            check([good[0], good[2], good[1], good[3]], False)
            check([*good, good[2]], False)
            check([good[0], good[1], good[2].replace(digest, '0' * 64), good[3]], False, expected_serial=False)
            wrong_serial = [good[0], good[1], good[2].replace(serial, 'c' * 20), good[3]]
            check(wrong_serial, False)
            check(wrong_serial, True, expected_serial=False)
    finally:
        os.chdir(previous)
print('Checked the ordered rebind trace and host verdict with and without a required serial.')
