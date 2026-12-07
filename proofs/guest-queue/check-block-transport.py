#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check socket lifecycle, representable capacity and transfer limits for the read-only export."""
from pathlib import Path
import re
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
crates = here.parents[1] / 'crates'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    opts = ['-q', '-Q', '.', 'TideGuest', '-output-directory', '.']
    units = ['ReadOnlyBlock', 'GuestCapacity', 'BlockLimits', 'Transport']
    for unit in units:
        f = unit + '.v'
        (w/f).write_bytes((here/f).read_bytes())
        sp.run(['rocq', 'compile', *opts, f], cwd=w, check=True)
    sp.run(['rocq', 'check', '-silent', '-Q', '.', 'TideGuest', *['TideGuest.' + u for u in units]], cwd=w, check=True)
    claims = ['Transport.ready_exact','Transport.incomplete_never_starts','Transport.actual_stop_trace',
              'Transport.dead_cannot_resume','GuestCapacity.gates','GuestCapacity.exact','GuestCapacity.final_read',
              'BlockLimits.offered_fits','BlockLimits.accepted_read','BlockLimits.both_limits_required']
    (w/'Audit.v').write_text('From Stdlib Require Import Strings.String.\nFrom TideGuest Require Import Transport GuestCapacity BlockLimits.\nSet Printing Width 2000.\nRedirect "capacity" Eval vm_compute in GuestCapacity.emit.\n' + ''.join('Print Assumptions '+c+'.\n' for c in claims))
    if sp.check_output(['rocq','compile',*opts,'Audit.v'], cwd=w, text=True).splitlines() != ['Closed under the global context'] * len(claims):
        raise SystemExit('unexpected transport assumptions')
    for name, file in [('start-rule', 'tidefs-guest-block/src/start-rule.inc'), ('stop-rule', 'tidefs-guest-block/src/stop-rule.inc'), ('capacity','tidefs-local-member/src/linux_block_sectors.inc')]:
        rule = re.fullmatch(r'\s*= "([^"\n]+)"\s*:\s*string\s*', (w/(name+'.out')).read_text())
        if not rule or (crates/file).read_text() != rule[1] + '\n':
            raise SystemExit('generated rule differs: '+file)
print('Checked read-only transport start/stop, sector capacity and aggregate transfer limits.')
