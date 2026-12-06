#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check pre-bind stop theorems and the oracle used by the socket tests."""
from pathlib import Path
import re
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in ('BeforeBind','Emit'):
        f = unit + '.v'
        (w/f).write_bytes((here/f).read_bytes())
        sp.run(['rocq','compile','-q','-Q','.','TideGuest','-output-directory','.',f],cwd=w,check=True)
    audit = sp.check_output(['rocq','check','-silent','-Q','.','TideGuest','-o','TideGuest.Emit'],cwd=w,stderr=sp.STDOUT,text=True)
    if audit.count(': <none>') != 4 or '* Axioms: <none>' not in audit:
        raise ValueError(audit)
    m = re.fullmatch(r'\s*= "([-R]{8})"(?:%string)?\s*: string\s*',(w/'cases.out').read_text())
    if not m or (here/'cases.txt').read_text()!=m[1]+'\n':
        raise ValueError('Rust oracle differs from checked setup-stop cases')
    print('Checked eight setup-stop cases:', m[1])
