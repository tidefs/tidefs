#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the mutable bank and the guard it calls together, with no assumed callees."""
from pathlib import Path
import os
import re
import subprocess
import tempfile

here = Path(__file__).resolve().parent
src = here.parents[1] / 'crates/tidefs-guest-queue/src'

def annotated(s, old, new):
    if s.count(old) != 1:
        raise ValueError(f'expected unique source anchor: {old}')
    return s.replace(old, new)

def extract(path):
    text = path.read_text()
    m = re.fullmatch(r'\s*= "([a-zA-Z0-9_() .=&|,:+{}<>]+)"\s*: string\s*', text)
    if not m:
        raise ValueError('unexpected Rocq expression framing')
    return m[1]

with tempfile.TemporaryDirectory() as work:
    w = Path(work)
    for unit in ('QueueLifetime','TicketGuard','EmitTicket','RegisterStep','RegisterSpec'):
        f = unit + '.v'
        (w/f).write_bytes((here/f).read_bytes())
        subprocess.run(['rocq','compile','-q','-Q','.','TideGuest','-output-directory','.',f],cwd=w,check=True)
    subprocess.run(['rocq','check','-silent','-Q','.','TideGuest','TideGuest.RegisterStep','TideGuest.RegisterSpec'],cwd=w,check=True)
    guard = annotated((src/'ticket.rs').read_text(), ') -> bool {', ') -> (grant: bool)\n ensures grant == ('+extract(w/'ticket-rule.out')+')\n{')
    registers = (src/'registers.rs').read_text()
    registers = annotated(registers, ') -> RawReply {', ') -> (ret: RawReply)\n ensures '+extract(w/'register-rule.out')+'\n{')
    registers = annotated(registers, ') -> Self {', ') -> (q: Self)\n ensures q.epoch==0 && q.serial==0 && q.phase==0 && q.head==0 && q.limit==limit && q.slots==slots\n{')
    def module(name, body):
        return 'mod '+name+' { use vstd::prelude::*;\nverus! {\n'+body+'\n} }\n'
    harness = module('ticket',guard) + module('registers',registers)
    args = [os.environ.get('VERUS','verus'),'--no-cheating','--crate-type=lib','--compile','bank.rs']
    (w/'bank.rs').write_text(harness)
    subprocess.run(args,cwd=w,check=True)
    for old, new in [
        ('self.epoch += 1', 'self.epoch += 0'),
        ('self.serial += 1', 'self.serial += 0'),
        ('self.phase = 3,', 'self.phase = 4,'),
        ('t.head < self.slots', 't.head <= self.slots'),
        ('return RawReply::Denied;', 'self.head = 0; return RawReply::Denied;'),
        ('serial: self.serial,', 'serial: t.serial,'),
    ]:
        # Mutate only the executable statement, never the printed contract.
        (w/'bank.rs').write_text(annotated(harness,old,new))
        neg = subprocess.run(args,cwd=w,capture_output=True,text=True)
        if neg.returncode == 0 or 'postcondition not satisfied' not in neg.stderr+neg.stdout:
            raise RuntimeError(f'missing expected postcondition failure for {new}: {neg.stderr}{neg.stdout}')
        print('Rejected mutant: '+new)
