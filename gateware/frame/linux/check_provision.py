# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the serial management application with Linux and named owners."""

import array
import json
import os
import pty
import select
import socket
import struct
import subprocess as sp
import sys
import tempfile
from contextlib import ExitStack
from functools import partial
from pathlib import Path

from manager import REPORT, ROOT, binding, enroll, receive, resume
from recovery import approve, launch_config, run_guest
from storage import manager, member_state, provision, refused, require


def mapping(attachments):
    config = dict(region=511, tag='cardfs-parent-home-01-lab-0123456789')
    for key, (selection, *_rest) in zip(('block', 'file'), attachments):
        config[key] = dict(dma_base=1 << 20, dma_limit=0x10000000,
                           card_mac=bytes(selection['card']).hex(),
                           owner_mac=bytes(selection['owner']).hex(),
                           attachment=selection['attachment'], timeout=32768)
    return config


def live_steps(stack, peer, attachments, owners, links, ctl, request, guest, *, wrong=None, cut=False):
    pending = iter((b'SERIAL: block unbound', b'SERIAL: file wrote while block retired',
                    b'SERIAL: file unbound', b'SERIAL: block wrote while file retired'))
    marker = next(pending)
    retired = 0

    def start_successor(selection, root, history, files):
        successor, local = socket.socketpair()
        with successor, local:
            child, setup, errors = stack.enter_context(manager(peer, history, selection, root,
                                                               local, links[files]))
            setup.settimeout(120)
            local.close()
            token = b'F' if files else b'B'
            fds = array.array('i', [successor.fileno()])
            require(ctl.sendmsg([b'a' + token], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, fds)]) == 2,
                    'short successor request')
        return child, setup, errors, None

    def step(lines):
        nonlocal marker, retired
        if marker is None or marker not in lines:
            return
        files = marker in (b'SERIAL: file unbound', b'SERIAL: block wrote while file retired')
        token = b'F' if files else b'B'
        if marker.endswith(b'unbound'):
            request.sendall(token)
            require(request.recv(1) == token, 'FLR did not drain')
            ctl.sendall(b'r' + token)
            receipt = ctl.recv(2 + REPORT.size)
            child, setup, errors, _ = owners[files]
            require(len(receipt) == 2 + REPORT.size and receipt[:2] == b'r' + token,
                    'missing selected clean retirement')
            require(child.wait(timeout=120) == 0 and receive(setup, REPORT.size) == receipt[2:]
                    and not setup.recv(1), 'manager did not confirm exact handback')
            retired = REPORT.unpack(receipt[2:])[0]
            require(retired > 0, 'wrong retired owner')
            owners[files] = None, setup, errors, None
        else:
            if not files and wrong is not None:
                child, setup, errors, _ = start_successor(*wrong, files)
                require(ctl.recv(10) == b'xB', 'wrong successor was not refused')
                require(child.wait(timeout=120) != 0 and not setup.recv(1),
                        'wrong successor received a clean return')
                errors.seek(0)
                require(b'missing card drain' in errors.read(), 'wrong successor did not serve a grant')
            selection, root, history, _ = attachments[files]
            owners[files] = start_successor(selection, root, history, files)
            reply = ctl.recv(10)
            if cut:
                require(not files and not reply, 'broker accepted a short successor reply')
                return True
            require(reply == b'a' + token + struct.pack('<Q', retired + 1), 'successor not admitted')
        marker = next(pending, None)
        guest.sendall(b'go\n')
    return step


def check_unresolved(attachments, sessions):
    for (selection, _, history, _), last in zip(attachments, sessions, strict=True):
        with history.open('rb') as state:
            try:
                resume(state.fileno(), binding(selection), None)
            except ValueError as error:
                require('unresolved attachment handback' in str(error), 'wrong reopen refusal')
                require(resume(state.fileno(), binding(selection), last)[0] == last + 1,
                        'wrong unresolved session')
            else:
                raise AssertionError('short serial reply cleared busy history')


def refuse_launch(peer, board_map, approvals, members):
    def state():
        return [(entry[2].read_bytes(), member_state(member))
                for entry, member in zip(approvals, members, strict=True)]

    before = state()
    second = approvals[1]
    generation, digest = ROOT.unpack(second[3])
    wrong = ROOT.pack(generation, bytes([digest[0] ^ 1]) + digest[1:])
    for fence, attachments, reason in (
            (b'', approvals, b'recovery requires an explicit platform fence'),
            (b'R', [approvals[0], (*second[:3], wrong)], b'Pool root differs from explicit approval')):
        with ExitStack() as stack:
            master, slave = pty.openpty()
            stack.callback(os.close, master)
            stack.callback(os.close, slave)
            wires = []
            for _ in attachments:
                wire, ethernet = socket.socketpair(type=socket.SOCK_SEQPACKET)
                stack.enter_context(wire)
                wires.append(stack.enter_context(ethernet))
            args, fds = launch_config(stack, peer, os.ttyname(slave), board_map, attachments, wires)
            result = sp.run(args, input=fence, capture_output=True, pass_fds=fds, timeout=120)
            require(result.returncode != 0 and not result.stdout and reason in result.stderr,
                    'unsafe launcher did not refuse at the intended boundary')
            require(not select.select([master], [], [], 0)[0], 'refused launcher sent a board command')
        require(state() == before, 'refused launcher changed a history or Pool member')


def refuse_degraded(peer, attachments):
    for selection, root, history, _ in attachments:
        primary, replica = map(Path, selection['devices'])
        saved = replica.with_suffix('.offline')
        before = history.read_bytes(), member_state(primary), member_state(replica)
        replica.rename(saved)
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as wire:
                # The remaining member has the same Pool and dataset. Do not
                # let an ENOENT on a stale path stand in for roster admission.
                reduced = dict(selection, devices=[str(primary)])
                reason = (b'durable member roster' if 'Filesystem' in selection['export'] else
                          b'standalone volume probe requires the complete labelled topology')
                refused(peer, history, reduced, root, reason, wire)
            require(before == (history.read_bytes(), member_state(primary), member_state(saved)),
                    'degraded admission changed a member or attachment history')
        finally:
            saved.rename(replica)


def run(kernel, initrd, card, peer, cli, mode=None):
    with tempfile.TemporaryDirectory() as work:
        live, members = [], []
        for kind in ('block', 'file'):
            directory = Path(work) / kind
            directory.mkdir(mode=0o700)
            selection, root, member = provision(cli, directory, kind == 'file', mirror=mode == '--mirrors')
            history = directory / 'history'
            enroll(history, selection, 0)
            live.append((selection, root, history, None))
            members.append(member)
        config = mapping(live)
        raw = json.dumps(config).encode()
        if mode == '--mirrors':
            run_guest(kernel, initrd, card, peer, live, 'snapshot-seed', 1,
                      b'PASSED Linux wrote both snapshot sources', board_map=raw, configured=True)
            refuse_degraded(peer, live)
            print('PASSED both mirrored owners refused the reduced roster without a grant', flush=True)
            run_guest(kernel, initrd, card, peer, live, 'mirror-read', 2,
                      b'PASSED Linux read both restored mirror Pools', board_map=raw, configured=True)
            print('PASSED Linux verified both mirrored Pools after restoring the full roster')
            return
        if mode == '--replace':
            # Use a real volume with the same MAC/attachment and session, but
            # a different Pool and dataset. Do not retain it after refusal.
            other = Path(work) / 'wrong'
            other.mkdir(mode=0o700)
            selection, root, _ = provision(cli, other, False)
            history = other / 'history'
            enroll(history, selection, 1)
            run_guest(kernel, initrd, card, peer, live, 'serial-replace', 2,
                      b'PASSED Linux live serial replacement on both functions',
                      board_map=raw, replace=partial(live_steps, wrong=(selection, root, history)))
            run_guest(kernel, initrd, card, peer, live, 'serial-loss', 4, None,
                      board_map=raw, replace=partial(live_steps, cut=True), cut_rebind_reply=True)
            retired = (4, 3)
            check_unresolved(live, retired)
            print('PASSED durable replacement, sibling I/O, wrong successor and lost admission reply')
            successors = [approve(peer, selection, root, history, member, session)
                          for (selection, root, history, _), member, session
                          in zip(live, members, retired, strict=True)]
            refuse_launch(peer, raw, successors, members)
            print('PASSED stale sessions, missing fence and wrong roots refused without changing either Pool',
                  flush=True)
            run_guest(kernel, initrd, card, peer, successors, 'serial-recovered', (5, 4),
                      b'PASSED Linux recovered both devices after lost serial admission',
                      board_map=raw, configured=True)
            print('PASSED exact serial recovery and durable handback on both devices')
            return
        run_guest(kernel, initrd, card, peer, live, 'snapshot-seed', 1,
                  b'PASSED Linux wrote both snapshot sources', board_map=raw, configured=True)
        run_guest(kernel, initrd, card, peer, live, 'recovery-read', 2,
                  b'PASSED Linux card reads after real owner loss', board_map=raw)
        run_guest(kernel, initrd, card, peer, live, 'recovery-read', 3,
                  b'PASSED Linux card reads after real owner loss', board_map=raw,
                  cut_retirement_reply=True)
        check_unresolved(live, (3, 3))
        print('PASSED serial provisioning, clean returns and unresolved retirement after a lost reply')


if __name__ == '__main__':
    run(*sys.argv[1:])
