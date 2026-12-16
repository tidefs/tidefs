#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the held-inode virtiofs minority/handback history and a lost-reply retry with three Linux voters."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
from queue import Empty, Queue
import subprocess as sp
from threading import Event
import time

from machine import (Machines, VOTERS, applied_position, block_view, check_applied, cold_journal,
                     committed_edits, root_generation, root_slots, stage, verify_closed_member)
from reply_cut import EDIT, HeldReply, relays
from seed import FS, POOL, Lab as Seed, fingerprint, require
from virtiofs import run as guest


def network():
    links = json.loads(sp.check_output(['ip', '-j', 'link', 'show']))
    require(os.geteuid() == 0 and [link['ifname'] for link in links] == ['lo'],
            'require root in a fresh private network namespace')
    require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
            'require a private mount namespace')
    for args in (('link', 'set', 'lo', 'up'), ('link', 'add', 'nodebr', 'type', 'bridge'),
                 ('address', 'add', '192.0.2.254/24', 'dev', 'nodebr'), ('link', 'set', 'nodebr', 'up')):
        sp.run(['ip', *args], check=True)
    for slot in VOTERS:
        tap = f'nodetap{slot}'
        for args in (('tuntap', 'add', 'dev', tap, 'mode', 'tap'),
                     ('link', 'set', tap, 'master', 'nodebr'), ('link', 'set', tap, 'up')):
            sp.run(['ip', *args], check=True)


def address(slot):
    return f'192.0.2.{slot}:17660'


def holder(opts, root, number):
    state = opts.output / f'holder-{number}'
    state.mkdir(mode=0o700)
    cert = opts.output / 'cert'
    return ['--pool-id', POOL, '--dataset-id', FS, '--root', root,
            '--holder-id', ('aa' if number == 1 else 'bb') * 16, '--holder-incarnation', '1',
            '--state-dir', str(state), '--ca', str(cert / 'ca.der'),
            '--holder-certificate', str(cert / f'w{number}.der'), '--holder-key', str(cert / f'w{number}.key'),
            '--service-address', *((f'127.0.0.1:{17670 + i}' if opts.retry else address(i)) for i in VOTERS),
            '--service-name', 's1', 's2', 's3', '--service-incarnation', '1', '1', '1',
            '--service-certificate', *(str(cert / f's{i}.der') for i in VOTERS)]


def successor(opts, root, expected):
    target = opts.output / 'successor'
    target.mkdir()
    log = opts.output / 'successor.log'
    with log.open('xb') as out, sp.Popen([opts.cli, 'cluster', 'filesystem-mount', target, *holder(opts, root, 2)],
                                       stdout=out, stderr=out) as proc:
        try:
            until = time.monotonic() + 22
            while not target.is_mount():
                require(proc.poll() is None and time.monotonic() < until, f'FUSE did not mount: {log}')
                time.sleep(.025)
            require(os.listdir(target) == ['renamed'] and (target / 'renamed').read_bytes() == expected,
                    'fresh FUSE did not see the exact synced name and guest bytes')
            sp.run(['umount', target], timeout=10, check=True)
            require(proc.wait(timeout=15) == 0, 'fresh FUSE did not return its grant')
        finally:
            try:
                if target.is_mount():
                    sp.run(['umount', target], timeout=10, check=True)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=10)


def member(opts, slot):
    return opts.output / f'member-{slot}.raw'


def current(path):
    return max(root_slots(path), key=root_generation)


def verify(opts, root):
    decisions = []
    for slot in VOTERS:
        journal = cold_journal(opts, slot, f'verify-{slot}') / 'journal'
        raw = member(opts, slot)
        before = fingerprint(raw)
        with block_view(raw, read_only=True) as device:
            verify_closed_member(Seed(opts.cli, journal.parent), device, root, slot, journal)
        require(fingerprint(raw) == before, f'verification changed member {slot}')
        tags = (b'TFSWRIT1', b'TFSSIZE1', b'TFSRENA1') + ((b'TFSWRIT1',) if opts.retry else ())
        edits = committed_edits(journal, len(tags))
        require(tuple(payload[:8] for _, payload in edits) == tags, f'unexpected edit sequence on voter {slot}')
        if opts.retry:
            require(edits[-1][1][184:] == bytes(8) + b'Q', f'wrong lost-reply edit on voter {slot}')
        check_applied(raw, current(raw), edits)
        decisions.append(edits)
    require(len(set(decisions)) == 1, 'voters disagree on committed edits')
    print(f'all three cold journals and members agree on {len(decisions[0])} edits at {decisions[0][-1][0]}')


def workload(opts):
    root, helpers = stage(opts)
    with ExitStack() as stack:
        nodes = Machines(opts, stack, helpers, tap_prefix='nodetap')
        for slot in (2, 3):
            nodes.start(slot, 'initial')
        nodes.wait('enrollment listeners', lambda: all(nodes.heard(i, 'listening on') for i in (2, 3)), 45)
        nodes.start(1, 'initial', 'bootstrap')
        nodes.wait('initial majority', lambda: nodes.quorum(VOTERS), 45)
        require(len(nodes.boots) == 3, 'voters did not boot in separate kernels')
        stopped = []
        cutting, dropped, held = Event(), Queue(), HeldReply(EDIT)
        if opts.retry:
            def upstream(slot):
                return address(slot).rsplit(':', 1)[0], 17660
            stack.enter_context(relays(VOTERS, helpers['offers_alpn'], cutting, dropped,
                                       hold=held, upstream=upstream))
        before, selected = {}, {}

        def applied(slot):
            raw = member(opts, slot)
            return applied_position(raw, current(raw))

        def arm():
            nodes.wait('initial three edits applied everywhere', lambda: all(applied(i)[0] == 3 for i in VOTERS))
            before.update({i: root_generation(current(member(opts, i))) for i in VOTERS})
            cutting.set()

        def cut_before_reply():
            try:
                slot, size = dropped.get(timeout=5)
            except Empty as err:
                raise RuntimeError('no protected edit reply withheld') from err
            # The non-leader response can redirect but cannot return this edit result.
            require(nodes.heard(slot, 'confirmed a fresh majority') and size == 199,
                    f'cut did not see the original leader’s complete edit result: {(slot, size)}')
            nodes.stop(slot, cut=True)
            stopped.append(slot)
            cutting.clear()
            held.resume.set()
            print(f'killed leader {slot} before forwarding its protected edit reply ({size} bytes)', flush=True)

        def committed():
            pair = tuple(nodes.active)
            nodes.wait('surviving majority applied lost edit',
                       lambda: nodes.quorum(pair) and all(applied(i)[0] == 4 for i in pair), 45)
            require(len({applied(i) for i in pair}) == 1, 'survivors selected different edits')
            for i in pair:
                raw = member(opts, i)
                require(root_generation(current(raw)) == before[i] + 1, 'lost edit published more than once')
                selected[i] = fingerprint(raw)

        def settled():
            require(all(applied(i)[0] == 4 and fingerprint(member(opts, i)) == sha
                        for i, sha in selected.items()), 'guest retry appended or republished an edit')

        def cut():
            leader = next(i for i in VOTERS if nodes.heard(i, 'confirmed a fresh majority'))
            stopped.extend(i for i in VOTERS if i != leader)
            for i in stopped:
                nodes.stop(i, cut=True)
            require(tuple(nodes.active) == (leader,), 'not an isolated minority')
            print(f'voters {stopped} cut; only {leader} reachable', flush=True)

        def restore():
            for i in stopped:
                nodes.start(i, 'healed')
            nodes.wait('three voters after recovery', lambda: nodes.quorum(VOTERS) and len(nodes.boots) == 5, 45)

        def handback(expected):
            # Recover all original journals before the host claims the grant.
            if opts.retry:
                for i in stopped:
                    nodes.start(i, 'healed')
                nodes.wait('original leader caught up',
                           lambda: nodes.quorum(VOTERS) and all(applied(i)[0] == 4 for i in VOTERS), 45)
            for i in VOTERS:
                nodes.stop(i, cut=True)
            require(not nodes.active, 'not all original voters stopped')
            for i in VOTERS:
                nodes.start(i, 'cold')
            nodes.wait('cold quorum', lambda: nodes.quorum(VOTERS) and len(nodes.boots) == (7 if opts.retry else 8), 45)
            successor(opts, root, expected)

        guest(opts, ['cluster', 'filesystem-guest', *holder(opts, root, 1)], cut, restore, handback,
              retry=(arm, committed, settled) if opts.retry else None,
              before_unknown_edit=cut_before_reply if opts.retry else None)
        for i in VOTERS:
            nodes.stop(i, cut=True)
    verify(opts, root)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'kernel', 'busybox', 'guest_kernel', 'guest_busybox', 'guest_module'):
        p.add_argument(name, type=lambda s: Path(s).resolve(strict=True))
    p.add_argument('output', type=lambda s: Path(s).resolve())
    p.add_argument('--retry', action='store_true', help='kill the leader before the committed edit reply reaches the guest')
    # Use the same raw enrollment and VM boot helpers as the FUSE fixture.
    p.set_defaults(raw_members=True, accel='kvm', operation='rename', minority=True, member_mib=8,
                   reuse_cut=False, split_replay_cut=False, repair_full_window=False, native_holder=None,
                   native_owner_loss=False, native_staged_stop=False, native_recall=None,
                   replay_cut=False, reply_cut=False, warm_reply_cut=False, measure_raw_frontier=False,
                   expect_foreign_window_refusal=False, seed_install_cut=False, provision_stdout_full=False,
                   holder_return_cut=False, guest_x86_kvm=False)
    opts = p.parse_args()
    os.umask(0o077)
    network()
    opts.output.mkdir()
    opts.work = opts.output
    with (opts.output / 'guest-inputs.txt').open('x') as meta:
        for path in (opts.guest_kernel, opts.guest_busybox, opts.guest_module):
            print(f'{fingerprint(path)}  {path}', file=meta)
    workload(opts)


if __name__ == '__main__':
    main()
