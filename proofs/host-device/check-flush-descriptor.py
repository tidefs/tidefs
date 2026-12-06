#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check descriptor admission rules against the Rust modules Cargo builds."""
import json
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
root = here.parents[1]


def check(model, artifact, claims):
    with tempfile.TemporaryDirectory() as work:
        emitter = 'Emit' + model
        for unit in (model, emitter):
            name = unit + '.v'
            shutil.copyfile(here / name, Path(work) / name)
            output = sp.check_output(['rocq', 'compile', '-q', name], cwd=work, text=True)
        sp.run(['rocq', 'check', '-silent', emitter], cwd=work, check=True)
        Path(work, 'Audit.v').write_text(f'Require Import {model}.\n' + ''.join(
            f'Print Assumptions {claim}.\n' for claim in claims))
        audit = sp.check_output(['rocq', 'compile', '-q', 'Audit.v'], cwd=work, text=True)
        if audit.splitlines() != ['Closed under the global context'] * len(claims):
            raise SystemExit(audit)
        raw = ''.join(json.loads(line) + '\n' for line in output.splitlines()).encode()
        generated = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=work)
        if generated != (root / artifact).read_bytes():
            raise SystemExit(f'{artifact} does not match {model}')


check('FlushDescriptor', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/flush_descriptor.rs',
      ('admitted_exact', 'range_precedes_address', 'dispatch_exact'))
check('DescriptorWindow', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_io/descriptor_window.rs',
      ('granted_exact', 'short_refused', 'read_tail_untouched'))
check('BlockProjection', 'apps/tidefs-block-volume-adapter-daemon/src/block_projection.rs',
      ('accepted', 'same_bytes', 'membership', 'round_trip', 'backing_span_exact'))
print('Checked ordinary FLUSH, buffer prefixes, and exact sector projection against generated Rust.')
