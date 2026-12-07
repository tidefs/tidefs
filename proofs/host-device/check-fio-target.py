#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check receipt, transfer and completion claims and the Rust job plan."""
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
plan = here.parents[1] / 'apps/tidefs-block-volume-adapter-daemon/src/ublk_control_open/fio_plan.rs'
with tempfile.TemporaryDirectory() as work:
    for unit in ('DeviceReceipt', 'FioTarget', 'EmitFioTarget'):
        name = unit + '.v'
        shutil.copyfile(here / name, Path(work) / name)
        output = sp.check_output(['rocq', 'compile', '-q', name], cwd=work, text=True)
    sp.run(['rocq', 'check', '-silent', 'EmitFioTarget'], cwd=work, check=True)
    claims = ('own_handle', 'transferred', 'complete_exact')
    Path(work, 'Audit.v').write_text('Require Import FioTarget.\n' + ''.join(
        f'Print Assumptions {claim}.\n' for claim in claims))
    audit = sp.check_output(['rocq', 'compile', '-q', 'Audit.v'], cwd=work, text=True)
    if audit.splitlines() != ['Closed under the global context'] * len(claims):
        raise SystemExit(audit)
    # Rocq renders an embedded quote as two quotes in its string literal.
    raw = ''.join(line[1:-1].replace('""', '"') + '\n' for line in output.splitlines()).encode()
    generated = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=work)
    if generated != plan.read_bytes():
        raise SystemExit('Rust job plan differs from EmitFioTarget')
