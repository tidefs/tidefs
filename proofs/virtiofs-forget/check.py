#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the hiprio schedule and the oracle consumed by the shared-ring tests."""
from pathlib import Path
import re
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
src = here.parents[1] / 'crates/tidefs-guest-ring/src'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in ('Forget', 'Admission', 'Cases'):
        f = unit + '.v'
        (w/f).write_bytes((here/f).read_bytes())
        sp.run(['rocq','compile','-q','-Q','.','TideGuest','-output-directory','.',f],cwd=w,check=True)
    audit = sp.check_output(['rocq','check','-silent','-Q','.','TideGuest','-o','TideGuest.Admission','TideGuest.Cases'],cwd=w,stderr=sp.STDOUT,text=True)
    if audit.count(': <none>') != 4 or '* Axioms: <none>' not in audit:
        raise ValueError(audit)
    for name, pattern, artifact in [('forget-completion',r'[a-zA-Z0-9();.{}? ]+',src/'forget-completion.inc'),('forget-cases',r'[AX]{128}',here/'cases.txt'),
        *((name, r'[a-z0-9._ &=>]+', src/(name+'.inc')) for name in ('forget-desc','forget-body'))]:
        text = (w/(name+'.out')).read_text()
        match = re.fullmatch(r'\s*= "('+pattern+r')"(?:%string)?\s*: string\s*',text)
        if not match or artifact.read_text() != match[1]+'\n':
            raise ValueError('differs from checked '+name+': '+text)
    print('Checked no-reply completion and 128 wire-shape cases')
