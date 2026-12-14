# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the serial management application with Linux and named owners."""

import json
import sys
import tempfile
from pathlib import Path

from manager import binding, enroll, resume
from recovery import run_guest
from storage import provision, require


def mapping(attachments):
    config = dict(region=511, tag='cardfs-parent-home-01-lab-0123456789')
    for key, (selection, *_rest) in zip(('block', 'file'), attachments):
        config[key] = dict(dma_base=1 << 20, dma_limit=0x10000000,
                           card_mac=bytes(selection['card']).hex(),
                           owner_mac=bytes(selection['owner']).hex(),
                           attachment=selection['attachment'], timeout=32768)
    return config


def check_unresolved(attachments):
    for selection, _, history, _ in attachments:
        with history.open('rb') as state:
            try:
                resume(state.fileno(), binding(selection), None)
            except ValueError as error:
                require('unresolved attachment handback' in str(error), 'wrong reopen refusal')
            else:
                raise AssertionError('short retirement reply cleared busy history')


def run(kernel, initrd, card, peer, cli):
    with tempfile.TemporaryDirectory() as work:
        live = []
        for kind in ('block', 'file'):
            directory = Path(work) / kind
            directory.mkdir(mode=0o700)
            selection, root, _ = provision(cli, directory, kind == 'file')
            history = directory / 'history'
            enroll(history, selection, 0)
            live.append((selection, root, history, None))
        config = mapping(live)
        raw = json.dumps(config).encode()
        run_guest(kernel, initrd, card, peer, live, 'snapshot-seed', 1,
                  b'PASSED Linux wrote both snapshot sources', board_map=raw)
        run_guest(kernel, initrd, card, peer, live, 'recovery-read', 2,
                  b'PASSED Linux card reads after real owner loss', board_map=raw)
        run_guest(kernel, initrd, card, peer, live, 'recovery-read', 3,
                  b'PASSED Linux card reads after real owner loss', board_map=raw,
                  cut_retirement_reply=True)
        check_unresolved(live)
        print('PASSED serial provisioning, clean returns and unresolved retirement after a lost reply')


if __name__ == '__main__':
    run(*sys.argv[1:])
