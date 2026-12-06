#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check flush outcomes and the Rust receipt code compiled by the ublk worker."""
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
artifact = here.parents[1] / 'apps/tidefs-block-volume-adapter-daemon/src/flush_receipt.rs'
with tempfile.TemporaryDirectory() as work:
    for unit in ('RootPublication', 'FlushReceipt', 'EmitFlushReceipt'):
        name = unit + '.v'
        shutil.copyfile(here / name, Path(work) / name)
        source = sp.check_output(['rocq', 'compile', '-q', name], cwd=work, text=True)
    sp.run(['rocqchk', '-silent', 'EmitFlushReceipt'], cwd=work, check=True)
    claims = ('failed_never_receipts', 'success_uses_current', 'flushed_floor',
              'raw_negative', 'raw_preserved', 'barrier_only_exact',
              'RootPublication.torn_backup_requires_prior_primary',
              'RootPublication.predecessor_repair_then_rotate')
    audit = Path(work) / 'Audit.v'
    audit.write_text('Require Import FlushReceipt.\n' + ''.join(f'Print Assumptions {c}.\n' for c in claims))
    checked = sp.check_output(['rocq', 'compile', '-q', audit.name], cwd=work, text=True)
    if checked.splitlines() != ['Closed under the global context'] * len(claims):
        raise SystemExit(checked)
    lines = source.splitlines()
    if not lines or any(len(s) < 2 or not (s[0] == s[-1] == '"') for s in lines):
        raise SystemExit('unexpected receipt emission')
    raw = ''.join(s[1:-1].replace('""', '"') + '\n' for s in lines).encode()
    result = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=work)
    if result != artifact.read_bytes():
        raise SystemExit('ublk receipt code differs from the checked rules')
print('Checked flush receipt, generation floor, takeover repair, error sign, and FUA routing.')
