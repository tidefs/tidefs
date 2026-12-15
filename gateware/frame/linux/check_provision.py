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
import time
from contextlib import ExitStack
from functools import partial
from pathlib import Path
from uuid import UUID

from boot import stop
from manager import REPORT, ROOT, binding, enroll, load_history, receive, resume, start_manager
from tap import open_tap
from recovery import approve, launch_config, run_guest
from storage import command, manager, member_state, provision, refused, require
from sume_control import BOOT, GRANT, MAGIC, checksum


def mapping(attachments):
    config = dict(region=511, tag='cardfs-parent-home-01-lab-0123456789')
    for key, (selection, *_rest) in zip(('block', 'file'), attachments):
        config[key] = dict(dma_base=1 << 20, dma_limit=0x10000000,
                           card_mac=bytes(selection['card']).hex(),
                           owner_mac=bytes(selection['owner']).hex(),
                           attachment=selection['attachment'], timeout=32768)
    return config


def live_steps(stack, peer, attachments, owners, links, ctl, request, guest, *, wrong=None, cut=False,
               grow=None):
    markers = (b'SERIAL: block unbound', b'SERIAL: file wrote while block retired',
               b'SERIAL: file unbound', b'SERIAL: block wrote while file retired')
    pending = iter(markers[:2] if grow is not None else markers)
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
            retired, _, closed, *_ = REPORT.unpack(receipt[2:])
            require(retired > 0, 'wrong retired owner')
            owners[files] = None, setup, errors, None
            if grow is not None:
                grow(attachments, retired, closed)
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


def refuse_taps(peer, board_map, live, members):
    before = [(entry[2].read_bytes(), member_state(member))
              for entry, member in zip(live, members, strict=True)]
    for swapped in (False, True):
        with ExitStack() as stack:
            master, slave = pty.openpty()
            stack.callback(os.close, master)
            stack.callback(os.close, slave)
            block = open_tap(stack, 'blkpool')
            file = (open_tap(stack, 'fspool') if swapped else
                    stack.enter_context(open('/dev/net/tun', 'r+b', buffering=0)))
            links = (file, block) if swapped else (block, file)
            args, fds = launch_config(stack, peer, os.ttyname(slave), board_map, live, links, 'frame_tap')
            result = sp.run(args, stdin=sp.DEVNULL, capture_output=True, pass_fds=fds, timeout=30)
            require(result.returncode != 0 and not result.stdout and
                    b'expected a distinct bound TAP' in result.stderr, 'wrong TAP admission outcome')
            require(not select.select([master], [], [], 0)[0], 'TAP refusal sent a board command')
        require(before == [(entry[2].read_bytes(), member_state(member))
                           for entry, member in zip(live, members, strict=True)],
                'TAP refusal changed a history or Pool member')
    print('PASSED unbound and swapped TAP ports refused before admission', flush=True)


def refuse_packets(peer, board_map, live, members, packet_fds):
    before = [(entry[2].read_bytes(), member_state(member))
              for entry, member in zip(live, members, strict=True)]
    _, block, _, file, unbound, wrong_protocol, outgoing = packet_fds
    for pair in ((file, block), (block, unbound), (block, wrong_protocol), (block, outgoing)):
        with ExitStack() as stack:
            master, slave = pty.openpty()
            stack.callback(os.close, master)
            stack.callback(os.close, slave)
            links = [stack.enter_context(os.fdopen(os.dup(fd), 'r+b', buffering=0)) for fd in pair]
            args, fds = launch_config(stack, peer, os.ttyname(slave), board_map, live, links,
                                      'frame_interface')
            result = sp.run(args, stdin=sp.DEVNULL, capture_output=True, pass_fds=fds, timeout=30)
            require(result.returncode != 0 and not result.stdout and
                    b'expected a dedicated bound TideFS packet socket' in result.stderr,
                    'wrong raw Ethernet admission outcome')
            require(not select.select([master], [], [], 0)[0], 'raw socket refusal sent a board command')
        require(before == [(entry[2].read_bytes(), member_state(member))
                           for entry, member in zip(live, members, strict=True)],
                'raw socket refusal changed a history or Pool member')
    print('PASSED raw Ethernet binding, protocol and outgoing-copy refusals', flush=True)


def refuse_open_ports(peer, board_map, live, members=(), quorum=None):
    def unchanged():
        return ([entry[2].read_bytes() for entry in live], [member_state(member) for member in members])

    before = unchanged()
    with ExitStack() as stack:
        master, slave = pty.openpty()
        stack.callback(os.close, master)
        stack.callback(os.close, slave)
        args, fds = launch_config(stack, peer, os.ttyname(slave), board_map, live, (),
                                  'frame_interface', open_ports=True, quorum=quorum)
        config = json.loads(args[-1].read_bytes())
        config['file']['frame_interface'] = 'no-tide-port'
        args[-1].write_text(json.dumps(config))
        failed = sp.run(args, stdin=sp.DEVNULL, capture_output=True, pass_fds=fds, timeout=30)
        require(failed.returncode != 0 and not failed.stdout and b'SUME launcher stopped (OSError)' in failed.stderr,
                'missing interface did not prevent launch')
        require(not select.select([master], [], [], 0)[0], 'failed bootstrap sent a board command')
    require(before == unchanged(), 'failed bootstrap changed a history or Pool member')
    print('PASSED missing second interface left both attachments untouched', flush=True)


def refuse_degraded(peer, selection, root, history, primary, absent):
    before = history.read_bytes(), member_state(primary), member_state(absent)
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as wire:
        # Pass only the survivor. An ENOENT on the old path would not test
        # the admission check against the durable roster.
        reduced = dict(selection, devices=[str(primary)])
        reason = (b'durable member roster' if 'Filesystem' in selection['export'] else
                  b'standalone volume probe requires the complete labelled topology')
        refused(peer, history, reduced, root, reason, wire)
    require(before == (history.read_bytes(), member_state(primary), member_state(absent)),
            'degraded admission changed a member or attachment history')


def mounted_pool(cli, selection, key, devices, action):
    pool = selection['pool_name']
    directory = devices[0].parent
    env = dict(os.environ, TMPDIR=str(directory), TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=key.hex())
    with tempfile.TemporaryDirectory(dir=directory) as mount:
        options = ['--read-only', '--rebuild-only'] if len(devices) == 1 else []
        owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mount,
                          *options, '--devices', *devices], stdin=sp.DEVNULL, stdout=sp.DEVNULL,
                         env=env, start_new_session=True)
        try:
            def admin(*args):
                return sp.check_output([cli, *args], env=env, stdin=sp.DEVNULL, timeout=120)

            deadline = time.monotonic() + 120
            while not os.path.ismount(mount):
                require(owner.poll() is None and time.monotonic() < deadline,
                        'host Pool owner did not mount')
                time.sleep(0.05)
            status = json.loads(admin('device', 'status', pool, '--json'))
            require(status['members_present'] == len(devices), 'host Pool owner opened the wrong roster')
            result = action(admin, status) if action is not None else None
            admin('pool', 'export', pool)
            require(owner.wait(timeout=120) == 0 and not os.path.ismount(mount),
                    'host Pool owner did not export')
            return result
        finally:
            try:
                if os.path.ismount(mount):
                    sp.run(['fusermount3', '-u', mount], timeout=10)
            finally:
                stop(owner)


def rebuild(cli, selection, key, primary):
    replacement = primary.with_name('replacement')
    with replacement.open('xb') as disk:
        disk.truncate(primary.stat().st_size)

    def replace_member(admin, status):
        require(status['access'] == 'ReadOnly' and status['health'] == 'Degraded'
                and status['members_missing'] == 1, 'rebuild owner is not a read-only survivor')
        missing, = [member for member in status['members'] if not member['present']]
        report = json.loads(admin('device', 'rebuild', selection['pool_name'], missing['device_guid'],
                                  replacement, '--json'))
        require(report['status'] == 'completed' and report['topology_committed']
                and report['namespace_read_only'] and report['recovery_mode'] == 'device-rebuild-only'
                and report['pool_uuid'] == bytes(selection['pool']).hex()
                and report['missing_device_guid'] == missing['device_guid']
                and report['new_device_guid'] != missing['device_guid']
                and report['new_device_path'] == str(replacement)
                and report['durable_device_index'] == missing['device_index']
                and report['objects_failed'] == 0 and report['objects_total'] > 0 and report['bytes_rebuilt'] > 0
                and report['objects_rebuilt'] == report['verified_receipt_count'] == report['objects_total'],
                'missing exact committed member rebuild and data receipts')
        return report['new_device_guid']

    guid = mounted_pool(cli, selection, key, (primary,), replace_member)

    def verify_roster(_, status):
        require(status['access'] == 'ReadWrite' and status['health'] == 'Online'
                and status['members_missing'] == 0
                and any(member['present'] and member['device_guid'] == guid
                        and member['runtime_locator'] == str(replacement) for member in status['members']),
                'cold Pool opened without the rebuilt member')

    mounted_pool(cli, selection, key, (primary, replacement), verify_roster)
    return replacement


def reopen_mirrors(kernel, initrd, card, peer, cli, live, raw, rebuild_members):
    keys = [root or os.urandom(32) for _, root, _, _ in live]
    if rebuild_members:
        # Rebuild-only mounts need an existing Pool root, even for the Pool
        # whose guest attachment is a volume rather than a filesystem.
        for (selection, _, _, _), key in zip(live, keys, strict=True):
            mounted_pool(cli, selection, key, tuple(map(Path, selection['devices'])), None)
    run_guest(kernel, initrd, card, peer, live, 'snapshot-seed', 1,
              b'PASSED Linux wrote both snapshot sources', board_map=raw, configured=True)
    reopened = []
    for (selection, root, history, token), key in zip(live, keys, strict=True):
        primary, replica = map(Path, selection['devices'])
        absent = replica.with_suffix('.offline')
        replica.rename(absent)
        refuse_degraded(peer, selection, root, history, primary, absent)
        if rebuild_members:
            before = history.read_bytes(), member_state(absent)
            replacement = rebuild(cli, selection, key, primary)
            require(before == (history.read_bytes(), member_state(absent)) and not replica.exists(),
                    'rebuild changed the old member or admitted a guest attachment')
        else:
            absent.rename(replica)
            replacement = replica
        reopened.append((dict(selection, devices=[str(primary), str(replacement)]), root, history, token))
    print('PASSED both mirrored owners refused the reduced roster without a grant', flush=True)
    run_guest(kernel, initrd, card, peer, reopened, 'mirror-read', 2,
              b'PASSED Linux read both restored mirror Pools', board_map=raw, configured=True)
    result = 'rebuilding onto new members' if rebuild_members else 'restoring the full roster'
    print(f'PASSED Linux verified both mirrored Pools after {result}')


def refuse_shrink(cli, attachment, member, kib):
    selection, _, history, _ = attachment
    target = selection['pool_name'] + '/' + selection['name']
    before = history.read_bytes(), member_state(member)
    args = [cli, 'volume', 'resize', target, '--json', '--size', f'{kib}KiB', '--devices', member]
    bad = sp.run(args, stdin=sp.DEVNULL, stdout=sp.PIPE, timeout=120)
    report = json.loads(bad.stdout)
    require(bad.returncode == 1 and report['ok'] is False
            and 'shrink would remove mapped tail blocks' in report['error'], 'mapped tail not refused')
    require(before == (history.read_bytes(), member_state(member)),
            'refused shrink changed the member or attachment history')


def shrink_volume(cli, attachment, member, discarded=False):
    refuse_shrink(cli, attachment, member, 4 if discarded else 60)
    selection, _, history, _ = attachment
    target = selection['pool_name'] + '/' + selection['name']
    before = history.read_bytes()
    size = 60 if discarded else 64
    report = command(cli, member, b'', 'volume', 'resize', target, '--size', f'{size}KiB')
    require(report['ok'] and report['size'] == size << 10 and history.read_bytes() == before,
            'safe shrink did not publish the exact size without changing attachment history')


def grow_volume(kernel, initrd, card, peer, cli, live, member, raw):
    # Expose two sparse blocks beyond sector 2**32 without allocating 2 TiB.
    size = (2 << 40) + (8 << 10)
    previous_close = None

    def expand(attachments, retired, closed):
        nonlocal previous_close
        selection, root, history, token = attachments[0]
        with history.open('rb') as state:
            require(load_history(state.fileno(), binding(selection)) == (retired, closed, False),
                    'block owner did not export before growth')
        before = history.read_bytes()
        target = selection['pool_name'] + '/' + selection['name']
        report = command(cli, member, b'', 'volume', 'resize', target, '--size', f'{size}B')
        require(report['ok'] and report['size'] == size and history.read_bytes() == before,
                'offline growth did not publish the exact capacity')
        # Resize reports the volume generation. The replacement grant must
        # instead open strictly beyond the last closing Pool generation.
        selected = dict(selection, minimum_generation=max(closed + 1, selection['minimum_generation']))
        attachments[0] = selected, root, history, token
        previous_close = closed

    run_guest(kernel, initrd, card, peer, live, 'grow-live', (2, 1),
              b'PASSED Linux reprobed only the grown block volume and synced its new end',
              board_map=raw, replace=partial(live_steps, grow=expand))
    selection, _, history, _ = live[0]
    with history.open('rb') as state:
        session, closed, busy = load_history(state.fileno(), binding(selection))
        require(previous_close is not None and session == 2 and closed > previous_close and not busy,
                'grown attachment did not close at a newer Pool generation')
    run_guest(kernel, initrd, card, peer, live, 'grow-cold', (3, 2),
              b'PASSED Linux read the grown block volume and file witness after cold reopen',
              board_map=raw, configured=True)
    print('PASSED single-function growth, filesystem continuity and cold readback')


def bridge_drops():
    report = json.loads(sp.check_output(['tc', '-j', '-s', 'filter', 'show', 'dev', 'blkcard', 'egress'],
                                        stdin=sp.DEVNULL, timeout=10))
    drops = [action['stats']['drops'] for rule in report
             for action in rule.get('options', {}).get('actions', [])
             if action['control_action']['type'] == 'drop']
    require(len(drops) == 1, 'expected one block reply drop rule')
    return drops[0]


def recover_bridge(kernel, initrd, card, peer, live, members, raw):
    require(bridge_drops() == 0, 'block reply drop rule must be unused')
    run_guest(kernel, initrd, card, peer, live, 'bridge-loss', 1,
              b'PASSED Linux synced virtio-fs after the block path fenced',
              board_map=raw, configured=True, tap=True)
    require(bridge_drops() == 2, 'expected both stable block replies to hit the bridge drop rule')
    selection, _, history, _ = live[1]
    with history.open('rb') as state:
        require(resume(state.fileno(), binding(selection), None)[0] == 2,
                'healthy file attachment did not return cleanly')
    recovered = [approve(peer, *live[0][:3], members[0], 1), live[1]]
    print('PASSED two stable block replies dropped, block handback refused and file returned cleanly', flush=True)
    run_guest(kernel, initrd, card, peer, recovered, 'bridge-recover', 2,
              b'PASSED Linux recovered the block write and sibling file',
              board_map=raw, configured=True, tap=True)
    require(bridge_drops() == 2, 'unexpected drop in successor')
    print('PASSED verified block successor read the write whose stable replies were lost')


def recover_file_sync(kernel, initrd, card, peer, live, members, raw):
    passed = b'PASSED Linux checked the file sync and independent block payload'
    run_guest(kernel, initrd, card, peer, live, 'file-sync-loss', 1, passed,
              board_map=raw, configured=True)
    selection, _, history, _ = live[0]
    with history.open('rb') as state:
        require(resume(state.fileno(), binding(selection), None)[0] == 2,
                'healthy block attachment did not return cleanly')
    recovered = [live[0], approve(peer, *live[1][:3], members[1], 1)]
    print('PASSED block returned cleanly and the unresolved file required exact approval', flush=True)
    run_guest(kernel, initrd, card, peer, recovered, 'file-sync-recover', 2, passed,
              board_map=raw, configured=True)
    print('PASSED recovered file bytes after both successful sync replies were lost')


def paired_root_probe(peer, raw, member, attachments, *, probe=False, fence=b'R', reason=None):
    def state():
        return [entry[2].read_bytes() for entry in attachments], member_state(member)
    before = state()
    with ExitStack() as stack:
        master, slave = pty.openpty()
        stack.callback(os.close, master)
        stack.callback(os.close, slave)
        links = []
        for _ in attachments:
            card_frame, owner_frame = socket.socketpair(type=socket.SOCK_SEQPACKET)
            stack.enter_context(card_frame)
            links.append(stack.enter_context(owner_frame))
        args, fds = launch_config(stack, peer, os.ttyname(slave), raw, attachments, links, paired=True)
        if probe:
            args.insert(-1, '--probe-paired-root')
        result = sp.run(args, input=fence, capture_output=True, pass_fds=fds, timeout=120)
        require(not select.select([master], [], [], 0)[0], 'probe or refusal sent a board command')
        if reason is not None:
            require(result.returncode != 0 and not result.stdout and reason in result.stderr,
                    f'unexpected paired recovery refusal: {result.stderr!r}')
        else:
            require(result.returncode == 0, f'paired root probe failed: {result.stderr!r}')
    require(state() == before, 'probe or refusal changed paired histories or Pool media')
    if reason is None:
        candidate = json.loads(result.stdout)
        require(candidate['event'] == 'recovery_candidate', 'wrong paired root report')
        return ROOT.pack(candidate['generation'], bytes.fromhex(candidate['digest']))


def approve_pair(peer, live, raw, member, *, mixed_history=False):
    for selection, _, history, _ in live:
        with history.open('rb') as state:
            last, _, busy = load_history(state.fileno(), binding(selection))
            require(last == 1 and busy, 'incomplete paired handback did not leave both histories busy')
    retired = [(dict(selection, retired_session=1), key, history, None)
               for selection, key, history, _ in live]

    without_board = partial(paired_root_probe, peer, raw, member)
    without_board(live, reason=b'SUME launcher stopped (ValueError)')
    without_board(retired, probe=True, fence=b'', reason=b'explicit platform fence')
    token = without_board(retired, probe=True)
    approved = [(selection, key, history, token) for selection, key, history, _ in retired]
    without_board([approved[0], live[1]], reason=b'both exact recorded sessions')
    generation, digest = ROOT.unpack(token)
    wrong = ROOT.pack(generation, bytes([digest[0] ^ 1]) + digest[1:])
    incorrect = [(selection, key, history, wrong) for selection, key, history, _ in retired]
    without_board([approved[0], incorrect[1]], reason=b'one approved root')
    without_board(incorrect, reason=b'SUME launcher stopped (ValueError)')
    selection, key, history, _ = approved[0]
    without_board([(dict(selection, retired_session=0), key, history, token), approved[1]],
                  reason=b'SUME launcher stopped (ValueError)')
    if mixed_history:
        # Model interruption between the two durable writes without altering
        # the real cut histories. The clean side can still be enrolled at zero.
        selection, key, _, _ = live[0]
        mixed = history.with_name('before-first-paired-grant')
        enroll(mixed, selection, 0)
        mixed_retired = [(dict(selection, retired_session=0), key, mixed, None), retired[1]]
        require(without_board(mixed_retired, probe=True) == token, 'mixed histories selected a different root')
    return approved


def check_returned_pair(approved):
    floors = []
    for selection, _, history, token in approved:
        generation, _ = ROOT.unpack(token)
        with history.open('rb') as state:
            last, floor, busy = load_history(state.fileno(), binding(selection))
            require(last == 2 and floor >= generation and not busy, 'paired recovery did not close both histories')
            floors.append(floor)
    require(floors[0] == floors[1], 'paired histories do not name the same closing generation')


def paired_recovery(kernel, initrd, card, peer, live, raw, member):
    run_guest(kernel, initrd, card, peer, live, 'recovery-write', 1, None,
              cut=True, board_map=raw, configured=True, paired=True)
    approved = approve_pair(peer, live, raw, member, mixed_history=True)
    print('PASSED paired recovery refusals and read-only probe, including a clean/busy history split', flush=True)
    run_guest(kernel, initrd, card, peer, approved, 'paired-read', 2,
              b'PASSED Linux read both datasets after the shared Pool was reopened',
              board_map=raw, configured=True, paired=True)
    check_returned_pair(approved)
    print('PASSED paired successors read both synced datasets after a real owner loss')


def paired_file_sync_loss(kernel, initrd, card, peer, live, raw, member):
    passed = b'PASSED Linux checked the file sync and independent block payload'
    run_guest(kernel, initrd, card, peer, live, 'file-sync-loss', 1, passed,
              board_map=raw, configured=True, paired=True)
    approved = approve_pair(peer, live, raw, member)
    print('PASSED failed shared handback kept both histories busy and required one exact root', flush=True)
    run_guest(kernel, initrd, card, peer, approved, 'file-sync-recover', 2, passed,
              board_map=raw, configured=True, paired=True)
    check_returned_pair(approved)
    print('PASSED cold shared Pool recovered the committed file and later synced block write')


def paired_replacement(kernel, initrd, card, peer, live, raw, member):
    run = partial(run_guest, kernel, initrd, card, peer, board_map=raw, configured=True, paired=True)
    run(live, 'paired-replace', 2, b'PASSED Linux read both paired successors without a card reboot',
        replace_pair=True)
    for selection, _, history, _ in live:
        with history.open('rb') as state:
            require(load_history(state.fileno(), binding(selection))[::2] == (2, False),
                    'replacement did not retire both successors')
    for fault, session in (('--cut-pair-install', 4), ('--cut-pair-reply', 7)):
        run(live, 'paired-replace', session, None, replace_pair=True, pair_fault=fault)
        for selection, _, history, _ in live:
            with history.open('rb') as state:
                require(load_history(state.fileno(), binding(selection))[::2] == (session, True),
                        'unconfirmed replacement did not leave both histories busy')
        retired = [(dict(selection, retired_session=session), key, history, None)
                   for selection, key, history, _ in live]
        if fault == '--cut-pair-reply':
            paired_root_probe(peer, raw, member, live, reason=b'SUME launcher stopped (ValueError)')
        token = paired_root_probe(peer, raw, member, retired, probe=True)
        approved = [(selection, key, history, token) for selection, key, history, _ in retired]
        run(approved, 'paired-read', session + 1,
            b'PASSED Linux read both datasets after the shared Pool was reopened')
        print(f'PASSED {fault}: unresolved pair recovered from the approved root', flush=True)


def paired_refused(peer, raw, selected, member, expected):
    before = [entry[2].read_bytes() for entry in selected], member_state(member)
    with ExitStack() as stack:
        master, slave = pty.openpty()
        stack.callback(os.close, master)
        stack.callback(os.close, slave)
        ends = [socket.socketpair(type=socket.SOCK_SEQPACKET) for _ in selected]
        for pair in ends:
            for sock in pair:
                stack.enter_context(sock)
        args, fds = launch_config(stack, peer, os.ttyname(slave), raw, selected,
                                  [pair[0] for pair in ends], paired=True)
        result = sp.run(args, stdin=sp.DEVNULL, capture_output=True, pass_fds=fds, timeout=120)
        require(result.returncode != 0 and not result.stdout and
                expected in result.stderr, f'wrong paired selection outcome: {result.stderr!r}')
        require(not select.select([master], [], [], 0)[0], 'pair refusal sent a board command')
    require(before == ([entry[2].read_bytes() for entry in selected], member_state(member)),
            'pair refusal activated the Pool or changed a history')


def paired_snapshots(kernel, initrd, card, peer, cli, live, raw, member):
    run_guest(kernel, initrd, card, peer, live, 'snapshot-seed', 1,
              b'PASSED Linux wrote both snapshot sources', board_map=raw, configured=True, paired=True)
    snapshots = []
    root = live[1][1]
    for selection, key, history, _ in live:
        name = selection['name'] + '@retained'
        target = selection['pool_name'] + '/' + name
        env = dict(os.environ, TMPDIR=str(member.parent), TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=root.hex())
        sp.run([cli, 'snapshot', 'create', target, '--devices', member], env=env,
               stdin=sp.DEVNULL, check=True, timeout=120)
        identity = command(cli, member, root, 'snapshot', 'get', target, 'identity.guid')
        snapshot_id = list(UUID(identity['value']).bytes)
        require(identity['ok'] and snapshot_id != selection['dataset'], 'snapshot is not distinct')
        kind, = selection['export']
        exported = {kind: dict(selection['export'][kind], read_only=True)}
        snapshot = dict(selection, name=name, dataset=snapshot_id, export=exported)
        snapshot_history = history.with_suffix('.snapshot')
        enroll(snapshot_history, snapshot, 0)
        snapshots.append((snapshot, key, snapshot_history, None))
    command(cli, member, root, 'volume', 'resize', 'cardfs/disk', '--size', '136KiB')
    for lane, (selection, key, history, _) in enumerate(snapshots):
        wrong = dict(selection, dataset=live[lane][0]['dataset'])
        mismatch = history.with_suffix('.wrong')
        enroll(mismatch, wrong, 0)
        selected = snapshots.copy()
        selected[lane] = (wrong, key, mismatch, None)
        paired_refused(peer, raw, selected, member, b'wrong dataset identity')
    print('PASSED neither paired snapshot could be substituted by its source', flush=True)
    run_guest(kernel, initrd, card, peer, [snapshots[0], live[1]], 'paired-snapshot-mixed', (1, 2),
              b'PASSED Linux kept the block snapshot immutable across a live filesystem commit',
              board_map=raw, configured=True, paired=True)
    before = member_state(member)
    run_guest(kernel, initrd, card, peer, snapshots, 'snapshot-read', (2, 1),
              b'PASSED Linux read both immutable snapshots', board_map=raw, configured=True, paired=True)
    require(before == member_state(member), 'two read-only snapshots modified the Pool')
    print('PASSED two immutable exports on one read-only Pool without altering media')
    run_guest(kernel, initrd, card, peer, [live[0], snapshots[1]], 'paired-file-snapshot', (2, 2),
              b'PASSED Linux synced the block device while the filesystem snapshot stayed immutable',
              board_map=raw, configured=True, paired=True)
    command(cli, member, root, 'filesystem', 'set', 'cardfs/parent', 'access.readonly=on')
    selection, key, history, _ = live[1]
    exported = {'Filesystem': dict(selection['export']['Filesystem'], read_only=True)}
    read_only = dict(selection, export=exported)
    read_only_history = history.with_suffix('.read-only')
    enroll(read_only_history, read_only, 0)
    run_guest(kernel, initrd, card, peer, [live[0], (read_only, key, read_only_history, None)],
              'paired-file-live-ro', (3, 1),
              b'PASSED Linux reopened the committed block data and the live read-only filesystem',
              board_map=raw, configured=True, paired=True)


def shared_pool(kernel, initrd, card, peer, cli, work, mode):
    if mode == '--block-space-refusal':
        armed = json.loads(Path(os.environ['TIDEFS_TEST_SPACE_POOL']).read_bytes())
        file, root, volume = armed['file'], bytes.fromhex(armed['root']), armed['volume']
        member = Path(file['devices'][0])
    else:
        file, root, member = provision(cli, work, True)
        volume = command(cli, member, root, 'volume', 'create', 'cardfs/disk', '--size', '128KiB')
    block = dict(file, name='disk', dataset=list(UUID(volume['id']).bytes), card=[2, 0, 0, 0, 0, 1],
                 owner=[2, 0, 0, 0, 0, 2], attachment=0x42, export={'Volume': {'read_only': False}})
    live = [(block, b'', work / 'block', None), (file, root, work / 'file', None)]
    for selection, _, history, _ in live:
        enroll(history, selection, 0)
    raw = json.dumps(mapping(live)).encode()
    if mode == '--block-space-refusal':
        for session, phase in enumerate(('block-space-refusal', 'block-space-read'), start=1):
            run_guest(kernel, initrd, card, peer, live, phase, session,
                      b'PASSED Linux checked both devices after Pool space refusal',
                      board_map=raw, configured=True, paired=True)
        return
    if mode == '--paired-snapshots':
        paired_snapshots(kernel, initrd, card, peer, cli, live, raw, member)
        return
    if mode == '--replace-pair':
        paired_replacement(kernel, initrd, card, peer, live, raw, member)
        return
    if mode == '--recover-paired':
        paired_recovery(kernel, initrd, card, peer, live, raw, member)
        return
    if mode == '--paired-file-sync-loss':
        paired_file_sync_loss(kernel, initrd, card, peer, live, raw, member)
        return
    for wrong in (0, 1):
        selection, key, _, _ = live[wrong]
        wrong_id = list(selection['dataset'])
        wrong_id[0] ^= 1
        wrong_selection = dict(selection, dataset=wrong_id)
        wrong_history = work / f'wrong-{wrong}'
        enroll(wrong_history, wrong_selection, 0)
        selected = live.copy()
        selected[wrong] = (wrong_selection, key, wrong_history, None)
        paired_refused(peer, raw, selected, member, b'wrong dataset identity')
    print('PASSED each wrong paired dataset refused without activating the Pool', flush=True)
    run_guest(kernel, initrd, card, peer, live, 'block-only', 1,
              b'PASSED Linux synced virtio-blk without mounting virtio-fs',
              board_map=raw, configured=True, paired=True)
    for session, mode in enumerate(('tmpfile-seed', 'tmpfile-read'), start=2):
        run_guest(kernel, initrd, card, peer, live, mode, session,
                  b'PASSED Linux checked the published temporary file, remount write and sibling volume',
                  board_map=raw, configured=True, paired=True)
    print('PASSED published temporary file and sibling volume across a cold shared-Pool reopen')


def quorum_selection(selected, floor=1):
    return dict(pool=list(bytes.fromhex(selected['pool'])), dataset=list(bytes.fromhex(selected['dataset'])),
                minimum_generation=floor, card=[2, 0, 0, 0, 0, 3], owner=[2, 0, 0, 0, 0, 4], attachment=0x43,
                export={'QuorumFilesystem': dict(uid=0, gid=0, authority=list(bytes.fromhex(selected['root'])))})


def quorum_unused(spec, profile):
    selected = json.loads(Path(spec).read_bytes())
    cli = Path(profile) / 'bin/tidefsctl'
    floor = (1 << 64) - 1
    selection = quorum_selection(selected, floor)
    with ExitStack() as stack:
        history = Path(stack.enter_context(tempfile.TemporaryDirectory())) / 'history'
        enroll(history, selection, 0)
        before = history.read_bytes()
        card, local = (stack.enter_context(sock) for sock in socket.socketpair())
        _, ethernet = (stack.enter_context(sock) for sock in socket.socketpair(type=socket.SOCK_SEQPACKET))
        errors = stack.enter_context(tempfile.TemporaryFile())
        child, setup = stack.enter_context(start_manager(
            cli, history, selection, b'', local, ethernet, errors,
            ['cluster', 'filesystem-card', *selected['holder_args']]))
        local.close()
        card.settimeout(35)
        require(not card.recv(1), 'manager exposed a regressed grant to the card')
        require(child.wait(timeout=5) != 0 and not setup.recv(1), 'unexpected handback')
        errors.seek(0)
        report = errors.read()
        require(b'regressed quorum grant' in report and b'unconfirmed' not in report,
                f'wrong admission outcome: {report!r}')
        require(history.read_bytes() == before, 'failed pre-admission changed the card history')
    print('PASSED regressed quorum grant never reached the card and left history unchanged', flush=True)


def reconcile_return(device, attachment, cli, args, session, expected_error=None):
    selection, _, history, _ = attachment
    before = history.read_bytes()
    path = history.with_name(f'{device}-recovery.json')
    # No serial or frame descriptors are supplied to receipt recovery.
    path.write_text(json.dumps({device: dict(selection=selection, history=str(history),
                                            quorum_cli=str(cli), quorum_args=args)}))
    launcher = os.environ['TIDEFS_TEST_SUME_LAUNCHER']
    result = sp.run([launcher, f'--recover-{device}-return', str(session), path], stdin=sp.DEVNULL,
                    capture_output=True, timeout=130)
    if expected_error is not None:
        require(result.returncode == 1 and not result.stdout and expected_error in result.stderr
                and history.read_bytes() == before, f'bad recovery refusal: {result.stderr!r}')
        return None
    require(result.returncode == 0, f'{device} return recovery failed: {result.stderr!r}')
    report = json.loads(result.stdout)
    closed = report['closed']
    require(report == dict(event='recovered-handback', device=device, session=session, closed=closed),
            'wrong recovery receipt')
    with history.open('rb') as state:
        require(load_history(state.fileno(), binding(selection)) == (session, closed, False),
                'exact committed receipt did not clear the history')
    return closed


def quorum_file(kernel, initrd, card, peer, cli, work, spec):
    selected = json.loads(Path(spec).read_bytes())
    block, _, _ = provision(cli, work, False)
    file = quorum_selection(selected)
    live = [(block, b'', work / 'block.history', None), (file, b'', work / 'file.history', None)]
    for selection, _, history, _ in live:
        enroll(history, selection, 0)
    config = mapping(live)
    # Allow for a quorum operation, not just a local-memory round trip.
    config['file']['timeout'] = 1_000_000_000
    raw = json.dumps(config).encode()
    lost_edit = selected.get('lost_edit', False)
    guest_loss = selected.get('file_guest_loss', False)
    resize = selected.get('resize', False)
    successor = selected.get('successor_args')
    require(not (lost_edit and successor) and not (guest_loss and resize), 'choose one quorum file fault')
    args = selected['holder_args']

    def boot(mode, session, marker, holder, cut=None):
        return run_guest(kernel, initrd, card, peer, live, mode, session, marker,
                         board_map=raw, configured=True, quorum={'file': (cli, holder)}, cut_return=cut)

    def check_return(reports, session):
        returned = reports[2]
        with live[1][2].open('rb') as state:
            require(returned['closed'] > returned['opened']
                    and load_history(state.fileno(), binding(file)) == (session, returned['closed'], False),
                    'committed quorum return did not clear the exact card session')
        print(f"PASSED quorum file handback at committed index {returned['closed']}", flush=True)

    if resize:
        require(successor, 'resize requires a different holder for cold readback')
        check_return(boot('quorum-resize', 1, b'PASSED Linux synced quorum resize and refused crossing EOF limit', args), 1)
        check_return(boot('quorum-resize-read', 2,
                          b'PASSED Linux read exact resized file and block payload after cold handback', successor), 2)
        return

    if guest_loss and not lost_edit:
        require(successor, 'guest loss requires a different holder for cold readback')
        check_return(boot('quorum-file-crash', 1, b'QUORUM: filesystem rename synced before guest loss', args), 1)
        check_return(boot('quorum-file-read', 2, b'PASSED Linux read both ports after quorum file handback', successor), 2)
        return

    if lost_edit and guest_loss:
        boot('quorum-lost-edit-crash', 1, b'QUORUM: filesystem edit returned EIO before guest loss', args)
    elif lost_edit:
        boot('quorum-lost-edit', 1, b'PASSED Linux saw quorum edit EIO and synced local virtio-blk', args)
    else:
        reports = boot('quorum-file', 1, b'PASSED Linux synced quorum virtio-fs and local virtio-blk', args,
                       cut='file' if successor else None)
    if lost_edit or successor:
        with live[1][2].open('rb') as state:
            session, opened, busy = load_history(state.fileno(), binding(file))
            require(session == 1 and opened >= 1 and busy, 'lost reply cleared the file history')
        recover = partial(reconcile_return, 'file', live[1], cli)
        if lost_edit:
            recover(args, session, b'no valid checkpoint')
            print('PASSED unresolved quorum edit retained the card history', flush=True)
            return
        recover(args, session + 1, b'SUME launcher stopped (ValueError)')
        recover(successor, session, b'does not match the recorded owner or seed')
        wrong_seed = list(args)
        wrong_seed[wrong_seed.index('--root') + 1] = '55' * 32
        recover(wrong_seed, session, b'does not match the recorded owner or seed')
        closed = recover(args, session)
        require(closed > opened, 'regressed recovered quorum return')
        print(f'PASSED recovered exact quorum file handback at committed index {closed}', flush=True)
        check_return(boot('quorum-file-read', 2, b'PASSED Linux read both ports after quorum file handback', successor), 2)
    else:
        check_return(reports, 1)


def quorum_block_selection(selected):
    return dict(pool=list(bytes.fromhex(selected['pool'])), dataset=list(bytes.fromhex(selected['dataset'])),
                minimum_generation=1, card=[2, 0, 0, 0, 0, 1], owner=[2, 0, 0, 0, 0, 2], attachment=0x42,
                export={'QuorumVolume': dict(authority=list(bytes.fromhex(selected['roster_seal'])))})


def quorum_preboot(spec, profile):
    selected = json.loads(Path(spec).read_bytes())
    cli = str(Path(profile) / 'bin/tidefsctl')
    os.environ['TIDEFS_TEST_SUME_LAUNCHER'] = str(Path(profile) / 'bin/tidefs-sume-launch')
    block, file = quorum_block_selection(selected), quorum_selection(selected['filesystem'])
    with tempfile.TemporaryDirectory() as work, ExitStack() as stack:
        live = [(s, b'', Path(work) / name, None) for s, name in ((block, 'block'), (file, 'file'))]
        for selection, _, history, _ in live:
            enroll(history, selection, 0)
        raw = json.dumps(mapping(live)).encode()
        file_before = live[1][2].read_bytes()

        def launch_inputs(n, floor):
            serial, slave = pty.openpty()
            stack.callback(os.close, serial)
            stack.callback(os.close, slave)
            links = [stack.enter_context(sock) for _ in live
                     for sock in socket.socketpair(type=socket.SOCK_SEQPACKET)]
            quorum = {'block': (cli, selected['holder_args'][n]),
                      'file': (cli, selected['filesystem']['holder_args'][n])}
            args, fds = launch_config(stack, str(Path(profile) / 'bin/tidefs-card-owner'),
                                      os.ttyname(slave), raw, live, links[1::2], quorum=quorum)
            config = json.loads(args[-1].read_bytes())
            config['file']['selection']['minimum_generation'] = floor
            args[-1].write_text(json.dumps(config))
            return serial, args, fds

        def history(n):
            selection, _, path, _ = live[n]
            with path.open('rb') as state:
                return load_history(state.fileno(), binding(selection))

        def inspect(args, port, expected=None):
            inspected = sp.run([*args[:-1], '--inspect-history', port, args[-1]],
                               stdin=sp.DEVNULL, capture_output=True, timeout=5)
            if expected is None:
                require(inspected.returncode == 1 and not inspected.stdout,
                        'inspection reported a locked or damaged history')
                return
            session, generation, unresolved = expected
            require(inspected.returncode == 0 and json.loads(inspected.stdout) == {
                'event': 'attachment-history', 'device': port, 'session': session,
                'generation': generation, 'unresolved': unresolved,
            }, 'inspection did not report the exact attachment history')

        def receive_serial_boot(fd):
            frame = bytearray()
            size = 13 + 128 + 2 * GRANT + 4
            until = time.monotonic() + 30
            while len(frame) < size:
                require(select.select([fd], [], [], max(0, until - time.monotonic()))[0],
                        'fresh holders did not send a complete BOOT')
                part = os.read(fd, size - len(frame))
                require(part, 'short serial BOOT')
                frame.extend(part)
            return frame[:4] == MAGIC and frame[12] == BOOT and frame[-4:] == checksum(frame[:-4])

        serial, args, fds = launch_inputs(0, 1)
        block_before = live[0][2].read_bytes()
        damaged = file_before[:-1]
        live[1][2].write_bytes(damaged)
        try:
            inspect(args, 'file')
            refused = sp.run(args, stdin=sp.DEVNULL, capture_output=True, pass_fds=fds, timeout=60)
            require(not select.select([serial], [], [], 0)[0], 'damaged history attempted BOOT')
            require(live[0][2].read_bytes() == block_before and live[1][2].read_bytes() == damaged,
                    'damaged history advanced a session')
            require(refused.returncode == 1 and not refused.stdout and
                    b'file quorum history is not available for a new attachment' in refused.stderr,
                    'damaged file history did not refuse before either owner started')
        finally:
            live[1][2].write_bytes(file_before)
        print('PASSED damaged quorum file history refused before either owner or BOOT', flush=True)

        serial, args, fds = launch_inputs(0, 1)
        config = json.loads(args[-1].read_bytes())
        config['map']['file']['dma_base'] += 1
        args[-1].write_text(json.dumps(config))
        refused = sp.run(args, stdin=sp.DEVNULL, capture_output=True, pass_fds=fds, timeout=60)
        if select.select([serial], [], [], 0)[0]:
            require(receive_serial_boot(serial) and refused.returncode == 1 and not refused.stdout,
                    'unexpected serial traffic during invalid DMA window check')
            require(history(0)[::2] == (1, True) and history(1)[::2] == (1, True),
                    'unexpected attachment state after invalid BOOT')
            raise RuntimeError('invalid DMA window reached BOOT with both grants unresolved')
        require(refused.returncode == 1 and not refused.stdout and b'invalid board map' in refused.stderr,
                'unaligned DMA window did not give a map refusal')
        require(live[0][2].read_bytes() == block_before and live[1][2].read_bytes() == file_before,
                'invalid DMA window changed an attachment history')
        print('PASSED invalid DMA window refused before either owner or BOOT', flush=True)

        serial, args, fds = launch_inputs(0, 1)
        config = json.loads(args[-1].read_bytes())
        # Delay only the block owner's startup, not its checks or receipts.
        # The old launcher starts the file owner independently during this
        # wait. Let it obtain a real grant, then give block the same refusal.
        gate = Path(work) / 'block-start'
        wrapper = Path(work) / 'delayed-block'
        wrapper.write_text(f'#!{sys.executable}\n'
                           'import os, sys, time\n'
                           f'while not os.path.exists({str(gate)!r}): time.sleep(0.02)\n'
                           f'os.execv({cli!r}, [{cli!r}, *sys.argv[1:]])\n')
        wrapper.chmod(0o700)
        config['block']['quorum_cli'] = str(wrapper)
        # Refuse before consuming holder 1's activation, which the following
        # file-refusal case uses to obtain a prepared block grant.
        invalid_state = Path(work) / 'not-private'
        invalid_state.mkdir()
        invalid_state.chmod(0o755)
        block_args = config['block']['quorum_args']
        block_args[block_args.index('--state-dir') + 1] = str(invalid_state)
        args[-1].write_text(json.dumps(config))
        with sp.Popen(args, stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.PIPE, pass_fds=fds) as child:
            try:
                until = time.monotonic() + 8
                while (time.monotonic() < until and child.poll() is None
                       and live[1][2].read_bytes() == file_before):
                    time.sleep(0.05)
                gate.touch()
                out, err = child.communicate(timeout=50)
            finally:
                if child.poll() is None:
                    child.kill()
        require(child.returncode == 1 and not out and b'holder state_dir must be an absolute owner-only directory' in err,
                f'unexpected block refusal: {err!r}')
        require(not select.select([serial], [], [], 0)[0], 'refused block startup attempted BOOT')
        require(live[0][2].read_bytes() == block_before, 'refused block startup changed its history')
        require(live[1][2].read_bytes() == file_before, 'refused block startup reserved the file writer')
        print('PASSED refused block startup left the file writer untouched without BOOT', flush=True)

        serial, args, fds = launch_inputs(0, (1 << 64) - 1)
        result = sp.run(args, stdin=sp.DEVNULL, capture_output=True, pass_fds=fds, timeout=60)
        require(result.returncode == 1 and b'regressed quorum grant' in result.stderr and
                b'unconfirmed' not in result.stderr, f'unexpected file refusal: {result.stderr!r}')
        require(not select.select([serial], [], [], 0)[0], 'refused file startup attempted BOOT')
        receipts = [json.loads(line) for line in result.stdout.splitlines()]
        require(len(receipts) == 1, 'expected exactly one unused block return')
        receipt, = receipts
        closed = receipt['closed']
        require(receipt == dict(event='unused-return', device='block', session=1,
                                opened=receipt['opened'], closed=closed) and closed > receipt['opened'],
                'wrong unused block return')
        require(history(0) == (1, closed, False) and live[1][2].read_bytes() == file_before,
                'unused return did not clear the exact block history, or changed the file history')
        print(f'PASSED refused file startup returned the prepared block grant at index {closed} without BOOT',
              flush=True)

        # A fresh pair reaches serial BOOT, but gets no acknowledgement.
        serial, args, fds = launch_inputs(1, 1)
        inspect(args, 'block', (1, closed, False))
        with sp.Popen(args, stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.PIPE, pass_fds=fds) as child:
            try:
                require(receive_serial_boot(serial), 'fresh holders did not send a valid BOOT')
                inspect(args, 'block')
                out, err = child.communicate(timeout=18)
                require(child.returncode == 1 and not out and b'TimeoutError' in err,
                        'uncertain BOOT produced a positive receipt')
            finally:
                if child.poll() is None:
                    child.kill()
        session, opened, busy = history(0)
        require(session == 2 and opened >= closed and busy,
                'uncertain BOOT cleared or changed the block attachment history')
        file_session, file_opened, file_busy = history(1)
        require(file_session == 1 and file_busy,
                'uncertain BOOT cleared or changed the file attachment history')
        print('PASSED uncertain BOOT retained both grants without unused-return', flush=True)
        before = [path.read_bytes() for _, _, path, _ in live]
        inspect(args, 'block', (session, opened, True))
        inspect(args, 'file', (file_session, file_opened, True))
        require(before == [path.read_bytes() for _, _, path, _ in live], 'inspection changed a history')
        print('PASSED inspection found both exact sessions after lost BOOT without modifying histories', flush=True)


def quorum_block(kernel, initrd, card, peer, cli, work, spec):
    selected = json.loads(Path(spec).read_bytes())
    files = selected.get('filesystem')
    open_ports = selected.get('open_ports', False)
    failover = selected.get('failover', False)
    cut_write = selected.get('cut_write', False)
    guest_loss = selected.get('guest_loss', False)
    if files is None:
        file, root, _ = provision(cli, work, True)
    else:
        require(len(files['holder_args']) == 2, 'expected two quorum filesystem holders')
        file, root = quorum_selection(files), b''
    require(len(selected['holder_args']) == 2, 'expected two quorum block holders')
    block = quorum_block_selection(selected)
    live = [(block, b'', work / 'block.history', None), (file, root, work / 'file.history', None)]
    for selection, _, history, _ in live:
        enroll(history, selection, 0)
    config = mapping(live)
    # Keep the forced timeout within the simulator budget, while allowing
    # the real voters to produce the original stable response.
    lost_commit = selected.get('lost_commit', False)
    lost_return = selected.get('lost_return', False)
    require(not guest_loss or (files is not None and not any((failover, cut_write, lost_commit, lost_return))),
            'guest loss requires both quorum-backed devices and no other fault')
    require(not (failover and cut_write) and (not (failover or cut_write) or
            (files is not None and not lost_commit and not lost_return)),
            'select one live failover scenario with both quorum-backed devices and clean handback')
    require(not open_ports or (files is not None and not lost_commit and not lost_return),
            'packet startup requires both quorum-backed devices and clean handback')
    require(not (lost_commit and (lost_return or files is not None)),
            'lost block commit requires an independent local file port')
    config['block']['timeout'] = 262_144 if lost_commit else 1_000_000_000
    if files is not None:
        config['file']['timeout'] = 1_000_000_000
    raw = json.dumps(config).encode()
    reconcile = partial(reconcile_return, 'block', live[0], cli)

    if lost_commit:
        run_guest(kernel, initrd, card, peer, live, 'quorum-block-loss', 1,
                  b'PASSED Linux saw quorum block EIO and synced local virtio-fs', board_map=raw,
                  configured=True, quorum={'block': (cli, selected['holder_args'][0])})
        with live[0][2].open('rb') as state:
            session, opened, busy = load_history(state.fileno(), binding(block))
            require(session == 1 and opened >= 1 and busy, 'ambiguous write cleared the block history')
        reconcile(selected['holder_args'][0], 1, b'no valid checkpoint')
        print('PASSED ambiguous quorum block write retained the card history', flush=True)
        return
    if files is None:
        prefix = 'quorum-block'
        markers = (b'PASSED Linux synced quorum virtio-blk and local virtio-fs',
                   b'PASSED Linux read both ports after quorum block handback')
    elif failover:
        prefix = 'quorum-failover'
        markers = (b'PASSED Linux synced block through the new leader without reattaching',
                   b'PASSED Linux read both block writes and the file synced during outage after cold boot')
    elif cut_write:
        prefix = 'quorum-cut-write'
        markers = (b'PASSED Linux synced both writes despite losing the second quorum reply',
                   b'PASSED Linux cold-read both writes and the exact file after the leader cut')
    elif guest_loss:
        prefix = 'quorum-crash'
        markers = (b'QUORUM: ext4 rename synced before guest loss',
                   b'PASSED Linux replayed journaled ext4 and recovered both exact quorum copies')
    else:
        prefix = 'quorum-both'
        markers = (b'PASSED Linux journaled an ext4 copy on quorum virtio-blk from quorum virtio-fs',
                   b'PASSED Linux verified the exact quorum virtio-fs and ext4 copies after cold handback')
    for session, (phase, args, expected) in enumerate(zip(('write', 'read'), selected['holder_args'],
                                                          markers, strict=True), 1):
        quorum = {'block': (cli, args)}
        if files is not None:
            quorum['file'] = (cli, files['holder_args'][session - 1])
        if open_ports and session == 1:
            refuse_open_ports(peer, raw, live, quorum=quorum)
        cut_return = lost_return and session == 1
        if guest_loss:
            print(f'Quorum ext4 guest loss: boot {session} ({phase})', flush=True)
        reports = run_guest(kernel, initrd, card, peer, live, f'{prefix}-{phase}', session, expected,
                            board_map=raw, configured=True, quorum=quorum,
                            cut_return='block' if cut_return else None, open_ports=open_ports,
                            election=sys.stdin if failover and session == 1 else None)
        if cut_return:
            with live[0][2].open('rb') as state:
                recorded, opened, busy = load_history(state.fileno(), binding(block))
                require(recorded == session and busy, 'lost receipt reported a clean history')
            reconcile(args, session + 1, b'SUME launcher stopped (ValueError)')
            reconcile(selected['holder_args'][1], session, b'does not match the recorded owner or roster')
            closed = reconcile(args, session)
            require(closed > opened, 'regressed recovered quorum return')
            print(f'PASSED recovered exact quorum block handback at committed index {closed}', flush=True)
            if files is None:
                continue
        for n, device in enumerate(('block', 'file')):
            if device not in quorum or (cut_return and device == 'block'):
                continue
            selection, _, history, _ = live[n]
            returned = reports[n + 1 - int(cut_return)]
            with history.open('rb') as state:
                require(returned['closed'] > returned['opened'] and
                        load_history(state.fileno(), binding(selection)) == (session, returned['closed'], False),
                        f'committed quorum return did not clear the exact {device} session')
            print(f"PASSED quorum {device} handback at committed index {returned['closed']}", flush=True)


def run(kernel, initrd, card, peer, cli, mode=None, quorum_spec=None):
    packet_fds = None
    if mode == '--provision-packet':
        packet_fds = tuple(map(int, os.environ['TIDEFS_TEST_PACKET_FDS'].split(',')))
        require(len(packet_fds) == len(set(packet_fds)) == 7 and min(packet_fds) >= 3,
                'expected seven distinct fixture sockets')
    with tempfile.TemporaryDirectory() as work:
        if mode == '--quorum-file':
            quorum_file(kernel, initrd, card, peer, cli, Path(work), quorum_spec)
            return
        if mode == '--quorum-block':
            quorum_block(kernel, initrd, card, peer, cli, Path(work), quorum_spec)
            return
        if mode in ('--shared-pool', '--block-space-refusal', '--recover-paired', '--paired-snapshots', '--replace-pair',
                    '--paired-file-sync-loss'):
            shared_pool(kernel, initrd, card, peer, cli, Path(work), mode)
            return
        live, members = [], []
        mirrors = mode in ('--mirrors', '--rebuild-mirrors')
        for kind in ('block', 'file'):
            directory = Path(work) / kind
            directory.mkdir(mode=0o700)
            selection, root, member = provision(cli, directory, kind == 'file', mirror=mirrors)
            history = directory / 'history'
            enroll(history, selection, 0)
            live.append((selection, root, history, None))
            members.append(member)
        config = mapping(live)
        raw = json.dumps(config).encode()
        if mode == '--open-ports':
            refuse_open_ports(peer, raw, live, members)
            for session, method, marker in (
                    (1, 'snapshot-seed', b'PASSED Linux wrote both snapshot sources'),
                    (2, 'packet-read', b'PASSED Linux read both retained payloads through raw Ethernet')):
                run_guest(kernel, initrd, card, peer, live, method, session, marker,
                          board_map=raw, configured=True, open_ports=True)
            print('PASSED raw startup dropped capabilities and carried both devices across cold handback')
            return
        if packet_fds:
            refuse_packets(peer, raw, live, members, packet_fds)
            # The card makes its descriptors nonblocking; the owner sockets
            # stay blocking. Only the four working descriptors reach Linux.
            for fd in packet_fds[4:]:
                os.close(fd)
            for session, method, marker in (
                    (1, 'snapshot-seed', b'PASSED Linux wrote both snapshot sources'),
                    (2, 'packet-read', b'PASSED Linux read both retained payloads through raw Ethernet')):
                run_guest(kernel, initrd, card, peer, live, method, session, marker,
                          board_map=raw, configured=True, packet_fds=packet_fds[:4])
            print('PASSED dedicated raw Ethernet ports carried both devices across cold handback')
            return
        if mode == '--file-sync-loss':
            recover_file_sync(kernel, initrd, card, peer, live, members, raw)
            return
        if mode == '--bridge-loss':
            recover_bridge(kernel, initrd, card, peer, live, members, raw)
            return
        if mode == '--provision-tap':
            refuse_taps(peer, raw, live, members)
            run_guest(kernel, initrd, card, peer, live, 'snapshot-seed', 1,
                      b'PASSED Linux wrote both snapshot sources', board_map=raw, configured=True, tap=True)
            run_guest(kernel, initrd, card, peer, live, 'bridge-read', 2,
                      b'PASSED Linux read both retained payloads through Ethernet bridges', board_map=raw,
                      configured=True, tap=True)
            print('PASSED Ethernet bridges carried both devices across cold handback')
            return
        if mode == '--file-allocation':
            for session, method in enumerate(('allocation-seed', 'allocation-read'), start=1):
                run_guest(kernel, initrd, card, peer, live, method, session,
                          b'PASSED Linux checked KEEP_SIZE accounting and ZERO_RANGE neighbors',
                          board_map=raw, configured=True)
            print('PASSED file reservations and zeroed bytes survived a cold Pool reopen')
            return
        if mode == '--rename-flags':
            run_guest(kernel, initrd, card, peer, live, 'rename-seed', 1,
                      b'PASSED Linux refused replacement and exchanged names without retargeting handles',
                      board_map=raw, configured=True)
            run_guest(kernel, initrd, card, peer, live, 'rename-read', 2,
                      b'PASSED Linux reopened the exchanged names and payloads',
                      board_map=raw, configured=True)
            return
        if mode == '--sparse':
            for session, method in enumerate(('sparse-seed', 'sparse-read'), start=1):
                run_guest(kernel, initrd, card, peer, live, method, session,
                          b'PASSED Linux retained the sparse source, copied holes and both devices',
                          board_map=raw, configured=True)
            print('PASSED sparse copy offload, retained holes and independent data after cold handback')
            return
        if mode == '--zeroes':
            for session, method in enumerate(('zero-preserve', 'zero-unmap'), start=1):
                run_guest(kernel, initrd, card, peer, live, method, session,
                          b'PASSED Linux checked zeroes and retained neighbor', board_map=raw, configured=True,
                          block_ranges=(0, 1) if session == 1 else (1, 0))
                if session == 1:
                    refuse_shrink(cli, live[0], members[0], 60)
                    print('PASSED offline shrink refused after mapping-preserving zeroes', flush=True)
            shrink_volume(cli, live[0], members[0], discarded=True)
            print('PASSED offline shrink after zeroes with UNMAP', flush=True)
            run_guest(kernel, initrd, card, peer, live, 'discard-read', 3,
                      b'PASSED Linux saw the smaller disk and both retained payloads',
                      board_map=raw, configured=True)
            return
        if mode in ('--shrink', '--discard'):
            run_guest(kernel, initrd, card, peer, live, mode[2:] + '-seed', 1,
                      b'PASSED Linux synced both shrink sources', board_map=raw, configured=True)
            shrink_volume(cli, live[0], members[0], discarded=mode == '--discard')
            print('PASSED offline mapped-tail refusal and exact hole-only shrink', flush=True)
            run_guest(kernel, initrd, card, peer, live, mode[2:] + '-read', 2,
                      b'PASSED Linux saw the smaller disk and both retained payloads',
                      board_map=raw, configured=True)
            return
        if mirrors:
            reopen_mirrors(kernel, initrd, card, peer, cli, live, raw, mode == '--rebuild-mirrors')
            return
        if mode == '--grow':
            grow_volume(kernel, initrd, card, peer, cli, live, members[0], raw)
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
    if sys.argv[1:2] == ['--quorum-unused']:
        quorum_unused(*sys.argv[2:])
    elif sys.argv[1:2] == ['--quorum-preboot']:
        quorum_preboot(*sys.argv[2:])
    else:
        run(*sys.argv[1:])
