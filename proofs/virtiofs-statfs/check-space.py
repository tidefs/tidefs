#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Audit the canonical space rules and compare their Rust emission byte for byte."""
from pathlib import Path
import subprocess as sp
import tempfile

root = Path(__file__).resolve().parents[2]
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in ('MountSpace', 'EmitSpace'):
        name = unit + '.v'
        (w / name).write_bytes((root / 'proofs/mount-admission' / name).read_bytes())
        output = sp.check_output(['rocq', 'compile', '-q', '-output-directory', '.', name], cwd=w, text=True)
    audit = sp.check_output(['rocq', 'check', '-silent', '-o', 'EmitSpace'], cwd=w, text=True, stderr=sp.STDOUT)
    if audit.count(': <none>') != 4 or '* Axioms: <none>' not in audit:
        raise ValueError(audit)
    lines = output.splitlines()
    if not lines or any(len(line) < 2 or not (line.startswith('"') and line.endswith('"')) for line in lines):
        raise ValueError('unexpected accounting model output')
    raw = ''.join(line[1:-1].replace('""', '"') + '\n' for line in lines).encode()
    rust = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=w)
    if rust != (root / 'crates/tidefs-local-member/src/mount_space.rs').read_bytes():
        raise ValueError('Rust space report differs from the checked rules')
print('Checked canonical pool frame and dataset inode accounting.')
