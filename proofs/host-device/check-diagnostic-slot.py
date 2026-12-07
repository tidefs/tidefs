#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check fresh slot and recovery claims against the control runtime's emitted rule."""
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
artifact = here.parents[1] / 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/device_slot.rs'
with tempfile.TemporaryDirectory() as work:
    for unit in ('DeviceSlot', 'EmitDeviceSlot'):
        name = unit + '.v'
        shutil.copyfile(here / name, Path(work) / name)
        output = sp.check_output(['rocq', 'compile', '-q', name], cwd=work, text=True)
    sp.run(['rocq', 'check', '-silent', 'EmitDeviceSlot'], cwd=work, check=True)
    claims = ('recovery_exact', 'zero_is_concrete', 'publish_disjoint', 'temporary_slot_roundtrip')
    Path(work, 'Audit.v').write_text('Require Import DeviceSlot.\n' + ''.join(
        f'Print Assumptions {claim}.\n' for claim in claims))
    audit = sp.check_output(['rocq', 'compile', '-q', 'Audit.v'], cwd=work, text=True)
    if audit.splitlines() != ['Closed under the global context'] * len(claims):
        raise SystemExit(audit)
    raw = ''.join(line[1:-1].replace('""', '"') + '\n' for line in output.splitlines()).encode()
    generated = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=work)
    if generated != artifact.read_bytes():
        raise SystemExit('control-runtime reply validation differs from EmitDeviceSlot')
