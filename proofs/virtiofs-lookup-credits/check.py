#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Kernel-check the model and compare its emitted decisions to compiled Rust inputs."""
from pathlib import Path
import re
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
src = here.parents[1] / 'crates/tidefs-guest-ring/src'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in ('Credits.v', 'Program.v'):
        (w / unit).write_bytes((here / unit).read_bytes())
        sp.run(['rocq', 'compile', '-q', '-Q', '.', 'TideGuest', '-output-directory', '.', unit], cwd=w, check=True)
    audit = sp.check_output(['rocq', 'check', '-silent', '-Q', '.', 'TideGuest', '-o', 'TideGuest.Program'], cwd=w, stderr=sp.STDOUT, text=True)
    if audit.count(': <none>') != 4 or '* Axioms: <none>' not in audit:
        raise ValueError(audit)
    for name in ('grant', 'debit'):
        output = (w / (name + '.out')).read_text()
        m = re.fullmatch(r'\s*= "([^"\n]+)"\s*: string\s*', output)
        if not m or (src / ('lookup-' + name + '.inc')).read_text() != m[1] + '\n':
            raise ValueError('Rust differs from checked ' + name)
print('Checked lookup grants, debits, slot budget, isolation and reset; both Rust decisions match.')
