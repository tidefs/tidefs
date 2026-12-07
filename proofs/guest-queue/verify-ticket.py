#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the actual Rust body against the expression emitted by Rocq."""
import os
from pathlib import Path
import re
import subprocess
import tempfile

here = Path(__file__).resolve().parent
source = here.parents[1] / 'crates/tidefs-guest-queue/src/ticket.rs'
with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for name in ('QueueLifetime', 'TicketGuard', 'EmitTicket'):
        f = name + '.v'
        (w/f).write_bytes((here/f).read_bytes())
        subprocess.run(['rocq', 'compile', '-q', '-Q', '.', 'TideGuest', '-output-directory', '.', f], cwd=w, check=True)
    subprocess.run(['rocq','check','-silent','-Q','.','TideGuest','TideGuest.TicketGuard'],cwd=w,check=True)
    text = (w/'ticket-rule.out').read_text()
    result = re.fullmatch(r'\s*= "([a-z0-9_() =&|]+)"\s*: string\s*', text)
    if not result:
        raise ValueError('unexpected Rocq expression framing')
    rule = result[1]
    plain = source.read_text()
    signature, delimiter, body = plain.partition(') -> bool {\n')
    if not delimiter or delimiter in body:
        raise ValueError('expected exactly one boolean function signature')
    # The only edit is naming the return value and inserting its postcondition.
    # Do not translate, re-create or optimize the executable Rust body here.
    harness = 'use vstd::prelude::*;\nverus! {\n' + signature + ') -> (grant: bool)\n    ensures grant == (' + rule + ')\n{\n' + body + '\n}\n'
    (w/'ticket.rs').write_text(harness)
    tool = os.environ.get('VERUS', 'verus')
    args = [tool,'--no-cheating','--crate-type=lib','--compile','ticket.rs']
    subprocess.run(args,cwd=w,check=True)
    # Broken source must fail verification, not just parsing, compilation or setup.
    for name, old, new in [
        ('reused head in a new binding', 'epoch != ticket_epoch || ', ''),
        ('reused head in the same binding', ' || serial != ticket_serial', ''),
        ('stop before drain completes', 'phase != 2 && phase != 3', 'phase != 2'),
    ]:
        if body.count(old) != 1:
            raise ValueError('update negative control for the new implementation: ' + name)
        (w/'ticket.rs').write_text(harness.replace(old, new))
        neg = subprocess.run(args,cwd=w,capture_output=True,text=True)
        if neg.returncode == 0 or 'postcondition not satisfied' not in neg.stderr + neg.stdout:
            raise RuntimeError('missing expected postcondition failure: '+neg.stderr+neg.stdout)
        print('Rejected mutant: '+name)
