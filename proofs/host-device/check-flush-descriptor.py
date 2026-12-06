#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check ordinary FLUSH admission and compare its Rust artifact with Cargo's input."""
import json
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
artifact = here.parents[1] / 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/flush_descriptor.rs'
with tempfile.TemporaryDirectory() as work:
    for unit in ('FlushDescriptor', 'EmitFlushDescriptor'):
        name = unit + '.v'
        shutil.copyfile(here / name, Path(work) / name)
        output = sp.check_output(['rocq', 'compile', '-q', name], cwd=work, text=True)
    sp.run(['rocq', 'check', '-silent', 'EmitFlushDescriptor'], cwd=work, check=True)
    claims = ('admitted_exact', 'range_precedes_address', 'dispatch_exact')
    Path(work, 'Audit.v').write_text('Require Import FlushDescriptor.\n' + ''.join(
        f'Print Assumptions {claim}.\n' for claim in claims))
    audit = sp.check_output(['rocq', 'compile', '-q', 'Audit.v'], cwd=work, text=True)
    if audit.splitlines() != ['Closed under the global context'] * len(claims):
        raise SystemExit(audit)
    raw = ''.join(json.loads(line) + '\n' for line in output.splitlines()).encode()
    generated = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=work)
    if generated != artifact.read_bytes():
        raise SystemExit('ordinary FLUSH admission does not match the checked rule')
print('Ordinary FLUSH proofs and generated Rust match.')
