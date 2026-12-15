#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Launch named TideFS owners for SUME."""

import argparse
import json
import os
import select
import signal
import socket
import stat
import struct
import subprocess as sp
import time
from contextlib import ExitStack
from pathlib import Path

from manager import REPORT, ROOT, check_idle_history, inspect_history, receive, recover_return, start_manager
from packet import bound_packet
from sume_control import open_serial, plan, serve
from tap import bound_tap


PORTS = ('block', 'file')
QUORUM_PORTS = {'block': ('QuorumVolume', 'volume-card'),
                'file': ('QuorumFilesystem', 'filesystem-card')}


class LaunchRefused(ValueError):
    """Fixed, non-secret launcher diagnostics."""


def approved_root(config, selection, paired=False, probe=False):
    if 'retired_session' not in selection:
        if 'approved_root' in config:
            raise ValueError('root approval supplied without a retired session')
        return None
    session = selection['retired_session']
    if type(session) is not int or session < (0 if paired else 1):
        raise LaunchRefused('invalid retired session')
    if probe:
        if 'approved_root' in config:
            raise LaunchRefused('root probe does not take an approval')
        return None
    approved = config['approved_root']
    generation, digest = approved['generation'], bytes.fromhex(approved['digest'])
    if type(generation) is not int or len(digest) != 32 or not 1 <= generation < 1 << 64:
        raise LaunchRefused('invalid recovery approval')
    return ROOT.pack(generation, digest)


def mac(raw):
    return bytes.fromhex(raw.replace(':', ''))


def verify_frame_port(port, fd, owner_mac, interfaces):
    tap = port.get('frame_tap')
    interface = port.get('frame_interface')
    if 'frame_tap' in port and 'frame_interface' in port:
        raise LaunchRefused('choose one frame interface kind')
    mode = os.fstat(fd).st_mode
    if 'frame_tap' in port or not stat.S_ISSOCK(mode):
        if (not isinstance(tap, str) or not tap or len(tap) > 15 or tap in interfaces
                or not bound_tap(fd, tap.encode('ascii'))):
            raise LaunchRefused('expected a distinct bound TAP for each configured frame port')
        interfaces.add(tap)
        return
    # Inspect the inherited socket without taking ownership or changing it.
    frame = socket.socket(fileno=fd)
    try:
        if 'frame_interface' in port or frame.family == socket.AF_PACKET:
            if (not isinstance(interface, str) or not interface or interface in interfaces
                    or not os.get_blocking(fd) or not bound_packet(frame, interface, owner_mac)):
                raise LaunchRefused('expected a dedicated bound TideFS packet socket')
            interfaces.add(interface)
        elif (frame.family, frame.type) == (socket.AF_UNIX, socket.SOCK_SEQPACKET):
            frame.getpeername()  # A local fixture must already be connected.
        else:
            raise LaunchRefused('expected a whole-frame packet port')
    finally:
        frame.detach()


def deployment(config, probe=False):
    try:
        mapping = plan(config['map'])
    except (ValueError, KeyError, TypeError, AttributeError, struct.error):
        raise LaunchRefused('invalid board map; check DMA windows, MACs, attachment IDs, timeouts and tag') from None
    paired = config.get('shared_pool', False)
    if type(paired) is not bool or (probe and not paired):
        raise LaunchRefused('root probe requires shared_pool')
    ports, fds, pools, histories, interfaces = [], set(), set(), set(), set()
    for key, kind in zip(PORTS, ('Volume', 'Filesystem'), strict=True):
        port = config[key]
        selection = port['selection']
        quorum_kind, _ = QUORUM_PORTS[key]
        quorum = quorum_kind in selection['export']
        if quorum:
            kind = quorum_kind
            authority = bytes(selection['export'][kind]['authority'])
            args = port['quorum_args']
            if (paired or 'root_fd' in port or 'frame_tap' in port or 'retired_session' in selection
                    or 'approved_root' in port or len(authority) != 32 or not any(authority)
                    or not isinstance(args, list) or not args or not all(isinstance(arg, str) for arg in args)
                    or not Path(port['quorum_cli']).is_absolute()
                    or not os.access(port['quorum_cli'], os.X_OK)):
                raise LaunchRefused('quorum port requires a cold attachment, frame socket and quorum CLI')
        elif 'quorum_args' in port or 'quorum_cli' in port:
            raise LaunchRefused('quorum settings require a matching quorum selection')
        expected = config['map'][key]
        if (set(selection['export']) != {kind} or 'session' in selection or 'recovery' in selection
                or bytes(selection['card']) != mac(expected['card_mac'])
                or bytes(selection['owner']) != mac(expected['owner_mac'])
                or selection['attachment'] != expected['attachment']):
            raise LaunchRefused('board map and owner selection disagree')
        history = Path(port['history'])
        info = history.stat(follow_symlinks=False)
        identity = info.st_dev, info.st_ino
        pool = bytes(selection['pool'])
        if len(pool) != 16 or (not paired and pool in pools) or identity in histories:
            raise LaunchRefused('the two owners need separate Pools and histories')
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise LaunchRefused('expected a private enrolled history')
        pools.add(pool)
        histories.add(identity)
        root_fd = port['root_fd'] if key == 'file' and not quorum else None
        ethernet = port['frame_fd']
        for fd in (ethernet, root_fd) if key == 'file' and not quorum else (ethernet,):
            if type(fd) is not int or fd < 3 or fd in fds:
                raise ValueError('expected distinct inherited descriptors')
            os.fstat(fd)
            fds.add(fd)
        verify_frame_port(port, ethernet, bytes(selection['owner']), interfaces)
        ports.append((selection, history, ethernet, root_fd, approved_root(port, selection, paired, probe)))
    if paired:
        block, file = (port[0] for port in ports)
        modes = [block['export']['Volume']['read_only'], file['export']['Filesystem']['read_only']]
        if (len(pools) != 1 or block['devices'] != file['devices']
                or block['pool_name'] != file['pool_name'] or block['dataset'] == file['dataset']
                or block['attachment'] == file['attachment']):
            raise LaunchRefused('shared_pool requires two distinct datasets on one exact roster')
        if any(type(mode) is not bool for mode in modes):
            raise LaunchRefused('expected boolean read_only flags')
        if any('@' in selection['name'] and not mode for selection, mode in zip((block, file), modes)):
            raise LaunchRefused('snapshot attachment requires read-only access')
        retired = ['retired_session' in selection for selection in (block, file)]
        if (probe or any(retired)) and not all(retired):
            raise LaunchRefused('paired recovery requires both exact recorded sessions')
        if ports[0][-1] != ports[1][-1]:
            raise LaunchRefused('paired recovery requires one approved root')
    return mapping, ports


def secret(fd):
    deadline = time.monotonic() + 10
    key = bytearray()
    while True:
        remaining = max(0, deadline - time.monotonic())
        if not select.select([fd], [], [], remaining)[0]:
            raise TimeoutError('filesystem root key did not arrive')
        part = os.read(fd, 33 - len(key))
        key.extend(part)
        if not part or len(key) == 33:
            break
    if len(key) != 32:
        raise LaunchRefused('expected exactly 32 root key bytes')
    return key


def emit(event, **fields):
    print(json.dumps(dict(event=event, **fields), separators=(',', ':')), flush=True)


def reconcile(config, device, session):
    port = config[device]
    selection = port['selection']
    kind, worker = QUORUM_PORTS[device]
    if (config.get('shared_pool', False) or set(selection['export']) != {kind}
            or 'retired_session' in selection or 'approved_root' in port):
        raise LaunchRefused(f'return recovery requires the original quorum {device} selection')
    cli, args = Path(port['quorum_cli']), port['quorum_args']
    if (not cli.is_absolute() or not os.access(cli, os.X_OK)
            or not isinstance(args, list) or not args or not all(isinstance(arg, str) for arg in args)):
        raise LaunchRefused('invalid quorum owner for return recovery')
    closed = recover_return(Path(port['history']), selection, session, cli, ['cluster', worker, *args])
    emit('recovered-handback', device=device, session=session, closed=closed)


def launch(config, fences, probe=False, replace_pair=False):
    mapping, ports = deployment(config, probe)
    dual_quorum = all(QUORUM_PORTS[name][0] in port[0]['export']
                      for name, port in zip(PORTS, ports, strict=True))
    if dual_quorum:
        # A refusal already known locally must not acquire either grant.
        # Each manager repeats the check under its own exclusive lock.
        for name, (selection, history, *_) in zip(PORTS, ports, strict=True):
            try:
                check_idle_history(history, selection)
            except (OSError, ValueError):
                raise LaunchRefused(f'{name} quorum history is not available for a new attachment') from None
    if replace_pair and (probe or not config.get('shared_pool', False)):
        raise LaunchRefused('paired replacement requires a serving shared Pool')
    if probe or any(token is not None for *_, token in ports):
        # Only the platform supervisor may tell us that the old card, DMA
        # and owners have been stopped. Do not start a recovery probe on EOF.
        if not select.select([fences], [], [], 120)[0] or os.read(fences, 1) != b'R':
            raise LaunchRefused('recovery requires an explicit platform fence')
    with ExitStack() as stack:
        serial = None if probe else open_serial(config['serial'])
        if serial is not None:
            stack.callback(os.close, serial)
        root = bytearray()
        if ports[1][3] is not None:
            with os.fdopen(ports[1][3], 'rb', buffering=0) as credential:
                root = secret(credential.fileno())
        if config.get('shared_pool', False):
            from paired_owner import run
            try:
                run(config['peer'], mapping, ports, fences, serial, root, emit, serve, probe, replace_pair)
            finally:
                root[:] = bytes(len(root))
            return
        reports = {}

        def start_owners():
            for name, key, (selection, history, ethernet, root_fd, _) in zip(PORTS, b'BF', ports, strict=True):
                board, manager = socket.socketpair()
                stack.enter_context(board)
                with manager:
                    peer, args = config['peer'], ()
                    quorum_kind, command = QUORUM_PORTS[name]
                    if quorum_kind in selection['export']:
                        peer = config[name]['quorum_cli']
                        args = ['cluster', command, *config[name]['quorum_args']]
                    worker = start_manager(peer, history, selection, root if root_fd is not None else b'',
                                           manager, ethernet, peer_args=args)
                    reports[key] = stack.enter_context(worker)
                yield board

        try:
            # The broker reads each grant before advancing the iterator. Both
            # quorum ports have no Pool root approval or local root credential.
            owners = start_owners() if dual_quorum else list(start_owners())
        finally:
            root[:] = bytes(len(root))
        approvals = []
        for key, (*_, approval) in zip(b'BF', ports, strict=True):
            if approval is not None:
                _, setup = reports[key]
                if receive(setup, ROOT.size) != approval:
                    raise LaunchRefused('selected Pool root differs from explicit approval')
                approvals.append((setup, approval))
        for setup, approval in approvals:
            setup.sendall(approval)

        def finish(key, session, opened):
            child, setup = reports.pop(key)
            receipt = REPORT.unpack(receive(setup, REPORT.size))
            if child.wait(timeout=120) or setup.recv(1) or receipt[:2] != (session, opened) or receipt[2] < opened:
                raise ValueError('invalid durable handback')
            return receipt

        def handed_back(key, session, opened):
            receipt = finish(key, session, opened)
            block = key == ord('B')
            ranges = dict(discard=receipt[6], write_zeroes=receipt[7]) if block else {}
            emit('handback', device='block' if block else 'file',
                 session=session, opened=opened, closed=receipt[2], **ranges)

        def abandoned_block(session, opened):
            receipt = finish(ord('B'), session, opened)
            if receipt[2] <= opened or any(receipt[3:]):
                raise ValueError('invalid unused block return')
            emit('unused-return', device='block', session=session, opened=opened, closed=receipt[2])

        def file_guest_lost(session, opened):
            receipt = finish(ord('F'), session, opened)
            if receipt[2] <= opened:
                raise ValueError('invalid fenced guest-loss return')
            emit('guest-loss-handback', device='file', session=session, opened=opened, closed=receipt[2])

        def handback_unresolved(key, session):
            emit('handback-unresolved', device='block' if key == ord('B') else 'file', session=session)

        serve(serial, mapping, owners, fences, admitted=lambda sessions: emit('admitted',
              block=sessions[0], file=sessions[1]), handed_back=handed_back,
              prepared_block=abandoned_block if 'QuorumVolume' in ports[0][0]['export'] else None,
              file_guest_lost=file_guest_lost if 'QuorumFilesystem' in ports[1][0]['export'] else None,
              handback_unresolved=handback_unresolved if dual_quorum else None)
        if reports:
            raise ValueError('incomplete owner handback')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('config', type=Path, help='trusted deployment JSON; no secrets')
    parser.add_argument('--open-ports', action='store_true',
                        help='open the two configured Ethernet ports, then drop CAP_NET_RAW')
    parser.add_argument('--probe-paired-root', action='store_true',
                        help='report a recovered Pool root without opening the board or issuing grants')
    parser.add_argument('--replace-pair', action='store_true',
                        help='keep the serial line and histories for pair-wide replacement')
    recovery = parser.add_mutually_exclusive_group()
    recovery.add_argument('--inspect-history', choices=PORTS, metavar='PORT',
                          help='report the enrolled block or file session without opening the card')
    for device in PORTS:
        recovery.add_argument(f'--recover-{device}-return', type=int, metavar='SESSION',
                              help=f'confirm the old {device} grant from its saved drain checkpoint, without opening the card')
    args = parser.parse_args()
    if os.geteuid() == 0:
        raise SystemExit('run SUME with an unprivileged owner')
    device = 'file' if args.recover_file_return is not None else 'block'
    session = args.recover_file_return if device == 'file' else args.recover_block_return
    if session is not None and (
            not 0 < session < 1 << 64
            or args.open_ports or args.probe_paired_root or args.replace_pair):
        parser.error('return recovery requires a standalone nonzero card session')
    if args.inspect_history and (args.open_ports or args.probe_paired_root or args.replace_pair):
        parser.error('history inspection is a standalone command')

    def stopped(signum, frame):
        raise InterruptedError('launcher stopped')

    signal.signal(signal.SIGTERM, stopped)
    try:
        config = json.loads(args.config.read_bytes())
        if args.inspect_history:
            port = config[args.inspect_history]
            recorded, generation, unresolved = inspect_history(Path(port['history']), port['selection'])
            emit('attachment-history', device=args.inspect_history, session=recorded,
                 generation=generation, unresolved=unresolved)
            return
        if session is not None:
            reconcile(config, device, session)
            return
        with ExitStack() as stack:
            if args.open_ports:
                from packet_bootstrap import open_then_drop
                open_then_drop(stack, config)
            launch(config, 0, args.probe_paired_root, args.replace_pair)
    except LaunchRefused as error:
        raise SystemExit(f'SUME launcher refused: {error}') from None
    except (OSError, EOFError, ValueError, KeyError, TypeError, struct.error, sp.SubprocessError) as error:
        raise SystemExit(f'SUME launcher stopped ({type(error).__name__}); check fencing and owner histories') from None


if __name__ == '__main__':
    main()
