#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the checked-in writer rotation guard against the disk model."""
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
source = here.parents[1] / 'crates/tidefs-local-member/src/rotation_guard.rs'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in ('RootPublication', 'EmitRotation'):
        shutil.copyfile(here / (unit + '.v'), w / (unit + '.v'))
        sp.run(['coqc', '-q', '-output-directory', '.', unit + '.v'], cwd=w, check=True)
    sp.run(['coqchk', '-silent', 'RootPublication', 'EmitRotation'], cwd=w, check=True)
    claims = ('no_acknowledged_rollback', 'guard_refines',
              'disallows_unwitnessed_torn_backup', 'special_cases',
              'lowering_preserves_guard')
    audit = w / 'Audit.v'
    audit.write_text('Require Import RootPublication EmitRotation.\n' + ''.join(
        f'Print Assumptions {claim}.\n' for claim in claims))
    report = sp.check_output(['coqc', '-q', audit.name], cwd=w, text=True)
    if report.splitlines() != ['Closed under the global context'] * len(claims):
        raise RuntimeError(f'unexpected proof assumptions: {report}')
    print('Checked disk rotation and acknowledgement-floor proofs', flush=True)

    result = re.fullmatch(r'\s*= "([^"\n]+)"\s*:\s*string\s*',
                          (w / 'rotation-spec.out').read_text())
    if not result:
        raise RuntimeError('invalid emitted specification')
    # The adapter changes only the signature and prepends the postcondition.
    # Verus receives the exact executable function body included by root.rs.
    plain = source.read_text()
    sig = 'pub(super) fn guard(tip: u64, even: u64, odd: u64) -> bool {'
    if plain.count(sig) != 1:
        raise RuntimeError('production rotation guard signature changed')
    guard = plain.replace(sig, sig.replace('-> bool {',
        f'-> (ok: bool)\n    ensures ok == ({result[1]}),\n{{'))
    harness = 'use vstd::prelude::*;\nmod checked {\nuse super::*;\nverus! {\n' + guard + '\n}}\n'
    rs = w / 'rotation.rs'
    rs.write_text(harness)
    args = [os.environ.get('VERUS', 'verus'), '--no-cheating', '--crate-type=lib',
            '--edition=2021', '--compile', rs.name]
    sp.run(args, cwd=w, check=True)
    for correct, bad in [('even == prior', 'odd == prior'), ('return false;', 'return true;')]:
        if harness.count(correct) != 1:
            raise RuntimeError('update production-body negative control')
        rs.write_text(harness.replace(correct, bad, 1))
        mutant = sp.run(args, cwd=w, text=True, capture_output=True)
        if mutant.returncode == 0 or 'postcondition not satisfied' not in mutant.stderr:
            raise RuntimeError(f'negative control did not fail verification:\n{mutant.stderr}')
        print(f'Verus rejected {bad!r} in place of {correct!r}')
