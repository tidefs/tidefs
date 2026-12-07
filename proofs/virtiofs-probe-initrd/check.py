#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare the archive writer's complete layout module with the Rocq emission."""
import re
import subprocess as sp
import tempfile
from pathlib import Path

here = Path(__file__).resolve().parent
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    (w / 'ProbeArchive.v').write_bytes((here / 'ProbeArchive.v').read_bytes())
    sp.run(['rocq', 'compile', '-q', '-output-directory', '.', 'ProbeArchive.v'], cwd=w, check=True)
    audit = sp.check_output(['rocq', 'check', '-silent', '-o', 'ProbeArchive'], cwd=w, text=True, stderr=sp.STDOUT)
    if audit.count(': <none>') != 4 or '* Axioms: <none>' not in audit:
        raise ValueError(audit)

    def emitted(key):
        m = re.fullmatch(r'\s*= "((?:[^"\n]|"")+)"\s*: string\s*', (w / (key + '.out')).read_text())
        if not m:
            raise ValueError(key)
        return m[1].replace('""', '"') + '\n'

    expected = ('# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
                '# Generated from proofs/virtiofs-probe-initrd/ProbeArchive.v.\n' + emitted('initrd-fixed') +
                '\n\ndef header(ino, mode, links, size, namesize):\n' + emitted('initrd-header'))
    if (here.parents[1] / 'validation/guest-virtiofs/probe_archive_layout.py').read_text() != expected:
        raise ValueError('archive layout differs from the checked model')
print('Checked canonical records, module positions, alignment and emitted newc layout.')
