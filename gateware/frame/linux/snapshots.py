# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Serve immutable snapshots over both functions of the generated card."""

import os
import socket
import subprocess as sp
import sys
import tempfile
from pathlib import Path
from uuid import UUID

from manager import enroll
from recovery import run_guest
from storage import command, member_state, provision, refused, require


def run(kernel, initrd, card, peer, cli):
    require(os.geteuid() != 0 and os.access('/dev/kvm', os.W_OK), 'need unprivileged KVM')
    with tempfile.TemporaryDirectory() as work:
        live, members, saved = [], [], []
        for files in (False, True):
            directory = Path(work) / ('file' if files else 'block')
            directory.mkdir(mode=0o700)
            selection, root, member = provision(cli, directory, files)
            history = directory / 'history'
            enroll(history, selection, 0)
            live.append((selection, root, history, None))
            members.append(member)
        run_guest(kernel, initrd, card, peer, live, 'snapshot-seed', 1,
                  b'PASSED Linux wrote both snapshot sources')
        for (selection, root, history, _), member in zip(live, members):
            name = selection['name'] + '@retained'
            target = selection['pool_name'] + '/' + name
            env = dict(os.environ, TMPDIR=str(member.parent))
            if root:
                env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = root.hex()
            sp.run([cli, 'snapshot', 'create', target, '--devices', member], env=env,
                   stdin=sp.DEVNULL, check=True, timeout=120)
            identity = command(cli, member, root, 'snapshot', 'get', target, 'identity.guid')
            snapshot_id = list(UUID(identity['value']).bytes)
            require(identity['ok'] and snapshot_id != selection['dataset'], 'snapshot is not distinct')
            kind, = selection['export']
            export = {kind: dict(selection['export'][kind], read_only=True)}
            snapshot = dict(selection, name=name, dataset=snapshot_id, export=export)

            # Bind test histories to the exact offered identity so these
            # refusals exercise storage admission, not history equality.
            before = member_state(member)
            wire, ethernet = socket.socketpair(type=socket.SOCK_SEQPACKET)
            with wire, ethernet:
                for i, (wrong, failure) in enumerate((
                    (dict(snapshot, dataset=selection['dataset']), b'wrong dataset identity'),
                    (dict(snapshot, name=selection['name'] + '@absent'), b'dataset not found in catalog'),
                    (dict(snapshot, export=selection['export']), b'snapshot attachment requires read-only'),
                )):
                    invalid = history.with_name(f'invalid-{i}')
                    enroll(invalid, wrong, 0)
                    initial = invalid.read_bytes()
                    refused(peer, invalid, wrong, root, failure, ethernet)
                    require(initial == invalid.read_bytes(), 'invalid snapshot advanced history')
            require(before == member_state(member), 'invalid selection changed the Pool')
            snapshot_history = history.with_name('snapshot-history')
            enroll(snapshot_history, snapshot, 0)
            saved.append((snapshot, root, snapshot_history, None))
            if not root:
                command(cli, member, root, 'volume', 'resize', target.split('@')[0], '--size', '136KiB')
        run_guest(kernel, initrd, card, peer, live, 'snapshot-change', 2,
                  b'PASSED Linux wrote both snapshot sources')
        before = list(map(member_state, members))
        run_guest(kernel, initrd, card, peer, saved, 'snapshot-read', 1,
                  b'PASSED Linux read both immutable snapshots')
        require(before == list(map(member_state, members)), 'snapshot serve changed the Pool')


if __name__ == '__main__':
    run(*sys.argv[1:])
