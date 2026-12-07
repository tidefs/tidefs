#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare the ring expressions and bounded graph oracle with checked Rocq output."""
from pathlib import Path
import re
import subprocess
import sys
import tempfile

here = Path(__file__).resolve().parent
src = here.parents[1] / 'crates/tidefs-guest-ring/src'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in ('QueueLifetime', 'Completion', 'EmitCompletion', 'Descriptor', 'EmitDescriptor', 'DescriptorCases'):
        f = unit + '.v'
        (w/f).write_bytes((here/f).read_bytes())
        subprocess.run(['rocq', 'compile', '-q', '-Q', '.', 'TideGuest', '-output-directory', '.', f], cwd=w, check=True)
    subprocess.run(['rocq', 'check', '-silent', '-Q', '.', 'TideGuest', 'TideGuest.Completion', 'TideGuest.Descriptor'], cwd=w, check=True)
    for name in ('completion', 'guard', 'descriptor'):
        artifact = src / (name + '.inc')
        m = re.fullmatch(r'\s*= "([a-zA-Z0-9.*=>:,_();{}?& ]+)"\s*: string\s*', (w/(name + '.out')).read_text())
        if not m:
            raise ValueError('unexpected Rocq output')
        body = (m[1] + '\n').encode()
        if sys.argv[1:] == ['--write']:
            artifact.write_bytes(body)
        elif sys.argv[1:] or artifact.read_bytes() != body:
            raise SystemExit('unexpected arguments or generated completion body differs')
    cases = re.fullmatch(r'\s*= "([ABCX]{512})"\s*: string\s*', (w/'descriptor-cases.out').read_text())
    if not cases:
        raise ValueError('unexpected descriptor oracle output')
    artifact = src / 'descriptor-cases.txt'
    expected = (cases[1] + '\n').encode()
    if sys.argv[1:] == ['--write']:
        artifact.write_bytes(expected)
    elif artifact.read_bytes() != expected:
        raise SystemExit('descriptor graph oracle differs')
