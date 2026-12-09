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
    def compare(output, artifact):
        lines = output.splitlines()
        if not lines or any(len(line) < 2 or not (line.startswith('"') and line.endswith('"')) for line in lines):
            raise ValueError('unexpected model output')
        raw = ''.join(line[1:-1].replace('""', '"') + '\n' for line in lines).encode()
        rust = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=w)
        if rust != (root / artifact).read_bytes():
            raise ValueError(f'{artifact} differs from the checked rules')

    compare(output, 'crates/tidefs-local-member/src/mount_space.rs')
    name = 'CanonicalAttrs.v'
    (w / name).write_bytes((root / 'proofs/mount-admission' / name).read_bytes())
    output = sp.check_output(['rocq', 'compile', '-q', name], cwd=w, text=True)
    sp.run(['rocqchk', '-silent', 'CanonicalAttrs'], cwd=w, check=True)
    (w / 'Audit.v').write_text('Require Import CanonicalAttrs.\n' + ''.join(
        'Print Assumptions ' + claim + '.\n' for claim in ('write_bit_only', 'owner_only', 'sectors_cover_minimally')))
    closed = sp.check_output(['rocq', 'compile', '-q', 'Audit.v'], cwd=w, text=True)
    if closed.splitlines() != ['Closed under the global context'] * 3:
        raise ValueError(closed)
    compare(output, 'crates/tidefs-types-vfs-core/src/canonical_attrs.rs')
    for name in ('DirectoryPage.v', 'EmitDirectory.v'):
        (w / name).write_bytes((root / 'proofs/mount-admission' / name).read_bytes())
        output = sp.check_output(['rocq', 'compile', '-q', name], cwd=w, text=True)
    sp.run(['rocqchk', '-silent', 'EmitDirectory'], cwd=w, check=True)
    directory_claims = ('eof_exact', 'scan_exact', 'resume_exact', 'first_unfit', 'first_fits',
                        'plus_success_preserves_every_row', 'plus_returns_first_error',
                        'no_refs_on_refused_plus_reply', 'plus_refs_follow_emitted_prefix')
    (w / 'DirectoryAudit.v').write_text('Require Import DirectoryPage.\n' + ''.join(
        'Print Assumptions ' + claim + '.\n' for claim in directory_claims))
    closed = sp.check_output(['rocq', 'compile', '-q', 'DirectoryAudit.v'], cwd=w, text=True)
    if closed.splitlines() != ['Closed under the global context'] * len(directory_claims):
        raise ValueError(closed)
    compare(output, 'crates/tidefs-types-vfs-core/src/canonical_directory.rs')
    for name in ('DatasetSelection.v', 'EmitDataset.v'):
        (w / name).write_bytes((root / 'proofs/mount-admission' / name).read_bytes())
        output = sp.check_output(['rocq', 'compile', '-q', name], cwd=w, text=True)
    sp.run(['rocqchk', '-silent', 'EmitDataset'], cwd=w, check=True)
    claims = ('selected_exact', 'refusal_no_effect', 'takeover_exact', 'reasons_exact',
              'filesystem_row_exact', 'volume_mode_exact', 'export_exact', 'export_refuses')
    (w / 'SelectionAudit.v').write_text('Require Import DatasetSelection.\n' + ''.join(
        'Print Assumptions ' + claim + '.\n' for claim in claims))
    closed = sp.check_output(['rocq', 'compile', '-q', 'SelectionAudit.v'], cwd=w, text=True)
    if closed.splitlines() != ['Closed under the global context'] * len(claims):
        raise ValueError(closed)
    compare(output, 'crates/tidefs-local-member/src/mount_selection.rs')
    for unit, claims, artifact in [
        ('VolumeUsage', ('ordered_layout', 'partition', 'report_exact', 'sum_fits'), 'volume_usage'),
        ('FilesystemUsage', ('report_distinct', 'alias_only', 'last_link', 'fields_exact'), 'filesystem_usage'),
    ]:
        name = unit + '.v'
        (w / name).write_bytes((root / 'proofs/mount-admission' / name).read_bytes())
        output = sp.check_output(['rocq', 'compile', '-q', name], cwd=w, text=True)
        sp.run(['rocqchk', '-silent', unit], cwd=w, check=True)
        (w / 'UsageAudit.v').write_text(f'Require Import {unit}.\n' + ''.join(
            'Print Assumptions ' + claim + '.\n' for claim in claims))
        closed = sp.check_output(['rocq', 'compile', '-q', 'UsageAudit.v'], cwd=w, text=True)
        if closed.splitlines() != ['Closed under the global context'] * len(claims):
            raise ValueError(closed)
        compare(output, f'crates/tidefs-local-member/src/{artifact}.rs')
print('Checked canonical space, attributes, directory page, dataset selection and usage rules.')
