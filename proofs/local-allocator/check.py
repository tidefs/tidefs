#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the sparse frontier model and compare the emitted member scanner."""
import json
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
member = here.parents[1] / 'crates/tidefs-local-member/src'
emitters = {'EmitImportExtent': 'import_extent.rs', 'EmitImportScan': 'import_scan.rs'}
with tempfile.TemporaryDirectory(prefix='tidefs-import-scan-') as tmp:
    work = Path(tmp)
    for unit in ('Abandoned', 'ImportScan', 'ImportExtent', 'VoterAppendWindow', *emitters):
        source = unit + '.v'
        shutil.copyfile(here / source, work / source)
        output = sp.check_output(['rocq', 'compile', '-q', '-output-directory', '.', source], cwd=work, text=True)
        if unit in emitters:
            rust = ''.join(json.loads(line) + '\n' for line in output.splitlines())
            checked = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=rust.encode(), cwd=work)
            if checked != (member / emitters[unit]).read_bytes():
                raise SystemExit(f'{emitters[unit]} differs from the checked scan rules')
    sp.run(['rocq', 'check', '-silent', 'VoterAppendWindow', *emitters], cwd=work, check=True)
    claims = ('Abandoned.sparse_equals_dense', 'Abandoned.recovered_allocation_limit',
              'ImportScan.failed_read', 'ImportScan.failed_seek', 'ImportScan.checked_import',
              'ImportScan.rendered_window', 'ImportScan.rendered_hit', 'ImportScan.rendered_alignment',
              'ImportExtent.seek_legal', 'ImportExtent.seek_holes', 'ImportExtent.dense_without_holes',
              'ImportExtent.hard_error_refuses', 'ImportExtent.data_position_refines',
              'ImportExtent.hole_position_refines', 'ImportExtent.import_on_file', 'ImportExtent.torn_byte_preserved',
              'VoterAppendWindow.recovered_owner_never_reenters_spent_prefix',
              'VoterAppendWindow.completed_cursor_covers_submissions',
              'VoterAppendWindow.restart_never_reenters_submitted_frames',
              'VoterAppendWindow.interrupted_edit_discards_credit',
              'VoterAppendWindow.one_refill_covers_allocator_and_edit',
              'VoterAppendWindow.retry_seal_cut_bounded',
              'VoterAppendWindow.repeated_retry_funds_suffix',
              'VoterAppendWindow.crossing_refill_covers_edit',
              'VoterAppendWindow.interrupted_suffix_bound',
              'VoterAppendWindow.permission_is_a_half_open_interval')
    (work / 'Audit.v').write_text('Require Import Abandoned ImportScan ImportExtent VoterAppendWindow.\n' + ''.join(
        f'Print Assumptions {name}.\n' for name in claims))
    audit = sp.check_output(['rocq', 'compile', '-q', '-output-directory', '.', 'Audit.v'], cwd=work, text=True)
    if audit.splitlines() != ['Closed under the global context'] * len(claims):
        raise SystemExit('unexpected scan proof assumptions:\n' + audit)
print('Checked sparse scan against dense recovery and matched both production scanner modules.')
