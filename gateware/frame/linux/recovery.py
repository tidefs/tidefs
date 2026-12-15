# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Cut real local owners after Linux sync, then boot on verified successors."""

import json
import os
import pty
import select
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from boot import launch_guest, stop
from manager import REPORT, ROOT, enroll, receive
from packet import open_packet
from storage import manager, member_state, provision, refused, require
from tap import open_tap


OWNER_TAPS = ('blkpool', 'fspool')
CARD_TAPS = ('blkcard', 'fscard')


CUT = b'RECOVERY: both commits acknowledged'


def kill_owner(child):
    # The manager has exactly one worker. Signal that process incarnation,
    # not a process name or a shell pipeline, and let the manager observe EOF.
    children = Path(f'/proc/{child.pid}/task/{child.pid}/children').read_text().split()
    require(len(children) == 1, 'expected a live storage owner at the cut')
    pidfd = os.pidfd_open(int(children[0]))
    try:
        signal.pidfd_send_signal(pidfd, signal.SIGKILL)
    finally:
        os.close(pidfd)


def check_unprivileged(process):
    pids = [process.pid]
    for pid in pids:
        info = Path(f'/proc/{pid}/status').read_text().splitlines()
        values = {line.partition(':')[0]: line.partition(':')[2].strip() for line in info}
        require(values['Uid'].split() == [str(os.getuid())]*4 and
                all(int(values[cap], 16) == 0 for cap in ('CapInh', 'CapPrm', 'CapEff', 'CapAmb')) and
                values['NoNewPrivs'] == '1', 'raw port capability leaked into TideFS deployment')
        pids.extend(map(int, Path(f'/proc/{pid}/task/{pid}/children').read_text().split()))
    require(len(pids) == 5, 'expected launcher, both managers and both storage workers')


def launch_config(stack, peer, serial, board_map, attachments, links, frame_kind=None, open_ports=False,
                  paired=False, quorum=None):
    config = Path(stack.enter_context(tempfile.TemporaryDirectory())) / 'deployment.json'
    spec = dict(peer=peer, serial=serial, map=json.loads(board_map))
    if paired:
        spec['shared_pool'] = True
    fds = tuple(sock.fileno() for sock in links) if not open_ports else (None, None)
    for name, (selection, root, history, token), frame_fd in zip(
            ('block', 'file'), attachments, fds, strict=True):
        port = dict(selection=selection, history=str(history))
        if not open_ports:
            port['frame_fd'] = frame_fd
        if frame_kind is not None:
            port[frame_kind] = OWNER_TAPS[name == 'file']
        if token is not None:
            generation, digest = ROOT.unpack(token)
            port['approved_root'] = dict(generation=generation, digest=digest.hex())
        if root:
            read_key, write_key = os.pipe()
            stack.callback(os.close, read_key)
            with os.fdopen(write_key, 'wb') as credential:
                credential.write(root)
            port['root_fd'] = read_key
        if quorum is not None and name in quorum:
            port['quorum_cli'], port['quorum_args'] = quorum[name]
        spec[name] = port
    launcher = os.environ.get('TIDEFS_TEST_SUME_LAUNCHER')
    args = [launcher] if launcher else [sys.executable, '-EsB', Path(__file__).with_name('sume_launch.py')]
    if open_ports:
        args.append('--open-ports')
        fds = ()
    if 'root_fd' in spec['file']:
        fds += (spec['file']['root_fd'],)
    config.write_text(json.dumps(spec))
    return args + [config], fds


def run_guest(kernel, initrd, card, peer, attachments, mode, session, passed, cut=False,
              board_map=None, cut_retirement_reply=False, replace=None, cut_rebind_reply=False,
              configured=False, block_ranges=None, tap=False, packet_fds=None, open_ports=False, paired=False,
              replace_pair=False, pair_fault=None, quorum=None, cut_return=None, election=None):
    frame_kind = 'frame_tap' if tap else 'frame_interface' if packet_fds or open_ports else None
    require(not frame_kind or (configured and board_map is not None),
            'Ethernet interfaces require the configured launcher')
    require(not replace_pair or (paired and configured and replace is None and board_map is not None),
            'paired replacement requires configured serial management')
    bridge_loss = mode == 'bridge-loss'
    block_commit_loss = mode == 'quorum-block-loss'
    file_guest_loss = mode in ('quorum-file-crash', 'quorum-lost-edit-crash')
    guest_loss = mode == 'quorum-crash-write' or file_guest_loss
    require(not guest_loss or (configured and not paired and board_map is not None
                               and 'file' in (quorum or {})
                               and (file_guest_loss or 'block' in quorum)),
            'guest loss requires the configured quorum file owner')
    require(cut_return is None or (configured and not paired and cut_return in (quorum or {})),
            'receipt cut requires an independent quorum port')
    independent_cut = cut_return is not None and set(quorum) == {'block', 'file'}
    require(not independent_cut or cut_return == 'block', 'dual quorum receipt cut starts on block')
    block_fault = bridge_loss or block_commit_loss or cut_return == 'block'
    file_sync_loss = mode == 'file-sync-loss'
    lost_edit = mode in ('quorum-lost-edit', 'quorum-lost-edit-crash')
    file_fault = file_sync_loss or lost_edit or cut_return == 'file'
    failed_return = block_fault or file_fault
    require(not file_sync_loss or (configured and board_map is not None),
            'file failure requires configured serial management')
    require(not bridge_loss or tap, 'bridge loss requires TAP')
    sessions = (session, session) if isinstance(session, int) else session
    with ExitStack() as stack:
        def pair(kind=socket.SOCK_STREAM):
            return [stack.enter_context(sock) for sock in socket.socketpair(type=kind)]

        def launch(args, **kw):
            child = sp.Popen(args, start_new_session=True, **kw)
            stack.callback(stop, child)
            return child

        ports, owners, links = [], [], []
        for index, (selection, root, history, token) in enumerate(attachments):
            proxy, pci = pair()
            if tap:
                mac = open_tap(stack, CARD_TAPS[index])
                ethernet = open_tap(stack, OWNER_TAPS[index])
            elif open_ports:
                mac, ethernet = open_packet(stack, CARD_TAPS[index]), None
            elif packet_fds:
                mac, ethernet = [stack.enter_context(os.fdopen(os.dup(fd), 'r+b', buffering=0))
                                 for fd in packet_fds[2*index:2*index+2]]
            else:
                mac, ethernet = pair(socket.SOCK_SEQPACKET)
            links.append(ethernet)
            if configured:
                ports.append((proxy, pci, mac))
                continue
            board, local = pair()
            child, setup, errors = stack.enter_context(
                manager(peer, history, selection, root, local, ethernet))
            local.close()
            if replace is None:
                ethernet.close()
            setup.settimeout(120)
            if token is not None:
                require(receive(setup, ROOT.size) == token, 'recovery root changed')
                setup.sendall(token)
            ports.append((proxy, pci, mac, board))
            owners.append((child, setup, errors, token))
        blk, fs = ports
        controls = () if configured else (blk[3], fs[3])
        broker = broker_errors = None
        if board_map is not None:
            app, slave = pty.openpty()
            stack.callback(os.close, app)
            stack.callback(os.close, slave)
            fences, platform = pair()
            control_fds = app, platform.fileno()
        else:
            control_fds = tuple(sock.fileno() for sock in controls)
        fds = tuple(sock.fileno() for sock in (blk[0], fs[0], blk[2], fs[2])) + control_fds
        model_mode = '--single-session'
        if board_map is not None:
            model_mode = '--cut-retirement-reply' if cut_retirement_reply else '--provision'
        if bridge_loss:
            model_mode = '--bridge-loss'
        if block_commit_loss:
            model_mode = '--quorum-block-loss'
        if cut_return == 'block' and not independent_cut:
            model_mode = '--quorum-block-lost-return'
        if file_sync_loss:
            model_mode = '--file-sync-loss'
        if mode == 'sparse-seed':
            model_mode = '--sparse-copy'
        if mode == 'block-space-refusal':
            model_mode = '--block-space-refusal'
        if mode == 'block-only':
            model_mode = '--block-only'
        model_args = [card, *map(str, fds), model_mode]
        if replace_pair or replace is not None:
            request, model_control = pair(socket.SOCK_SEQPACKET)
            mode_arg = pair_fault or ('--cut-rebind-reply' if cut_rebind_reply else '--replace')
            model_args = [card, *map(str, fds), mode_arg, str(model_control.fileno())]
            fds += (model_control.fileno(),)
        model = launch(model_args, stdin=sp.DEVNULL, pass_fds=fds)
        if replace_pair or replace is not None:
            model_control.close()
            request.settimeout(120)
        if board_map is not None:
            platform.close()
            # Verilator allocates and initializes the full DDR model before
            # it can read the first command. Keep that outside the serial budget.
            fences.settimeout(120)
            require(fences.recv(1) == b'R', 'board model not ready for management')
            fences.settimeout(None)
            reports = None
            if configured:
                env = None
                if cut_return is not None:
                    cli, holder_args = quorum[cut_return]
                    env = dict(os.environ, TIDEFS_TEST_CUT_RETURN_CLI=str(cli))
                    shim = Path(__file__).resolve().with_name('cut_quorum_return.py')
                    quorum = dict(quorum, **{cut_return: (str(shim), holder_args)})
                args, fds = launch_config(stack, peer, os.ttyname(slave), board_map, attachments, links,
                                          frame_kind, open_ports, paired, quorum)
                if replace_pair:
                    args.insert(-1, '--replace-pair')
                reports = stack.enter_context(tempfile.TemporaryFile())
                if (paired and file_sync_loss) or lost_edit or block_commit_loss or cut_return is not None:
                    broker_errors = stack.enter_context(tempfile.TemporaryFile())
                # The test supervisor, not the card, confirms cold recovery.
                # Relay later FLR receipts from the model's separate stream.
                supervisor_input, fence_input = pair()
                broker = launch(args, stdin=supervisor_input, stdout=reports, stderr=broker_errors,
                                pass_fds=fds, env=env)
                supervisor_input.close()
                for channel in links:
                    if channel is not None:
                        channel.close()
                if any(token is not None for *_, token in attachments):
                    fence_input.sendall(b'R')
            else:
                config = Path(stack.enter_context(tempfile.TemporaryDirectory())) / 'map.json'
                config.write_bytes(board_map)
                fds = tuple(sock.fileno() for sock in controls)
                args = [sys.executable, '-B', Path(__file__).with_name('sume_control.py'),
                        os.ttyname(slave), config, *map(str, fds)]
                if replace is not None:
                    ctl, supervisor = pair(socket.SOCK_SEQPACKET)
                    ctl.settimeout(120)
                    fds += (supervisor.fileno(),)
                    args += ['--replacement-fd', str(supervisor.fileno())]
                broker = launch(args, stdin=fences, pass_fds=fds)
                if replace is not None:
                    supervisor.close()
                fences.close()
        if open_ports:
            until = time.monotonic() + 120
            while not os.pread(reports.fileno(), 4096, 0).endswith(b'\n'):
                require(broker.poll() is None and time.monotonic() < until,
                        'bootstrap did not admit both raw ports')
                time.sleep(0.1)
            check_unprivileged(broker)
            print('PASSED raw Ethernet launcher and storage workers dropped startup capabilities', flush=True)
        guest_input = sp.DEVNULL
        interactive = replace_pair or replace is not None or election is not None or guest_loss
        if interactive:
            guest_input, guest_output = pair()
        vm, serial = launch_guest(stack, launch, kernel, initrd, blk[1], fs[1],
                                  ' tidefs-' + mode, guest_input)
        if interactive:
            guest_input.close()
        if replace is not None:
            steps = replace(stack, peer, attachments, owners, links, ctl, request, guest_output)
        for sock in (*blk, *fs):
            sock.close()
        def reported():
            return [json.loads(line) for line in os.pread(reports.fileno(), 4096, 0).splitlines(keepends=True)
                    if line.endswith(b'\n')]

        def await_reports(count):
            deadline = time.monotonic() + 120
            while len(report := reported()) < count:
                require(broker.poll() is None and time.monotonic() < deadline,
                        'paired management did not report progress')
                time.sleep(0.1)
            return report

        try:
            replaced = False
            killed_guest = False
            election_steps = iter((b'QUORUM: block synced before cut', b'QUORUM: file synced during outage'))
            next_step = next(election_steps) if election is not None else None
            until = time.monotonic() + 600
            while True:
                data = os.pread(serial.fileno(), 1 << 20, 0).splitlines()
                if next_step is not None and next_step in data:
                    print(next_step.decode(), flush=True)
                    require(select.select([election], [], [], 90)[0] and election.readline() == 'go\n',
                            'voter fixture did not confirm the requested boundary')
                    guest_output.sendall(b'go\n')
                    next_step = next(election_steps, None)
                if replace_pair and not replaced and b'SERIAL: pair unbound' in data:
                    for device in (b'B', b'F'):
                        request.sendall(device)
                        require(request.recv(1) == device, 'paired FLR did not drain')
                        fence_input.sendall(device)
                    first = await_reports(3)
                    require(first[0] == dict(event='admitted', block=sessions[0] - 1, file=sessions[1] - 1)
                            and [event['event'] for event in first[1:]] == ['handback', 'handback']
                            and first[1]['closed'] == first[2]['closed'], 'missing clean paired return')
                    fence_input.sendall(b'P')
                    if pair_fault:
                        require(broker.wait(timeout=120) != 0 and reported() == first,
                                'unconfirmed pair reported admission')
                        # The model witnesses the supervisor withholding
                        # traffic on its separate platform stream.
                        fences.shutdown(socket.SHUT_WR)
                        require(model.wait(timeout=120) == 0, 'paired fault was not observed on the card')
                        stop(vm)
                        break
                    successor = await_reports(4)
                    require(successor[3] == dict(event='admitted', block=sessions[0], file=sessions[1]),
                            'wrong paired rebind report')
                    replaced = True
                    guest_output.sendall(b'go\n')
                if replace is not None and steps(data):
                    require(cut_rebind_reply and model.wait(timeout=120) == 0 and
                            broker.wait(timeout=120) != 0, 'unconfirmed rebind unexpectedly succeeded')
                    # The card process ended, so the DMA mappings it owned are
                    # gone. Stop the old guest before authorizing a successor.
                    stop(vm)
                    for child, setup, errors, _ in owners:
                        require(child.wait(timeout=120) != 0 and not setup.recv(1),
                                'short rebind reply certified clean return')
                        errors.seek(0)
                        require(b'missing card drain' in errors.read(), 'unexpected handback refusal')
                    break
                if cut and CUT in data and paired:
                    # No D is sent. The launcher must reap the failed owner
                    # and must not report a successful Pool export.
                    kill_owner(broker)
                    require(broker.wait(timeout=120) != 0, 'killed paired owner returned cleanly')
                    actual = [json.loads(line) for line in os.pread(reports.fileno(), 4096, 0).splitlines()]
                    require(actual == [dict(event='admitted', block=sessions[0], file=sessions[1])],
                            'unexpected paired receipt after owner loss')
                    stop(vm)
                    stop(model)
                    break
                if cut and CUT in data:
                    for child, _, _, _ in owners:
                        kill_owner(child)
                    for child, setup, errors, _ in owners:
                        require(child.wait(timeout=120) != 0 and not setup.recv(1),
                                'lost owner reported clean handback')
                        errors.seek(0)
                        require(b'owner stopped before drain' in errors.read(),
                                'manager did not observe the owner loss')
                    # No old card clocks, DMA proxies or worker survive into
                    # the two replacement attachments used by the next boot.
                    stop(vm)
                    stop(model)
                    break
                if guest_loss and vm.poll() is None and passed in data:
                    require(reported() == [dict(event='admitted', block=sessions[0], file=sessions[1])],
                            'launcher returned a grant before the guest cut')
                    stop(vm)
                    killed_guest = True
                if not cut and vm.poll() is not None:
                    expected_exit = -signal.SIGKILL if guest_loss else 0
                    require(vm.returncode == expected_exit and passed in data
                            and (not guest_loss or killed_guest), f'guest {mode} failed')
                    if configured:
                        fences.settimeout(120)
                        order = (b'F', b'B') if block_fault and not independent_cut else (b'B', b'F')
                        for device in order:
                            require(fences.recv(1) == device, 'wrong model fence receipt')
                            fence_input.sendall(b'X' if device == b'F' and file_guest_loss else device)
                        if replace_pair:
                            fence_input.shutdown(socket.SHUT_WR)
                        require((broker.wait(timeout=120) != 0) == failed_return,
                                'wrong configured management outcome')
                        if broker_errors is not None:
                            reason = (b'outcome unresolved; writer grant not returned' if lost_edit else
                                      b'SUME launcher stopped (ValueError)' if block_commit_loss else
                                      f'Withheld committed quorum {cut_return} return at index '.encode()
                                      if cut_return is not None else
                                      b'incomplete paired handback')
                            require(reason in os.pread(broker_errors.fileno(), 65536, 0),
                                    'owner did not refuse the unresolved handback')
                            if cut_return is not None:
                                print(next(line.decode() for line in os.pread(broker_errors.fileno(), 65536, 0)
                                           .splitlines() if line.startswith(reason)), flush=True)
                        fences.close()  # Keep the MAC descriptors live until the owners return.
                    require(model.wait(timeout=120) == 0, 'replacement card did not drain')
                    if cut_retirement_reply:
                        require(broker.wait(timeout=120) != 0, 'broker accepted a short retirement reply')
                        for child, setup, errors, _ in owners:
                            require(child.wait(timeout=120) != 0 and not setup.recv(1),
                                    'short retirement reply certified clean return')
                            errors.seek(0)
                            require(b'missing card drain' in errors.read(), 'unexpected handback refusal')
                        break
                    if broker and not configured:
                        require(broker.wait(timeout=120) == 0, 'serial management failed')
                    if configured:
                        actual = reported()
                        if independent_cut:
                            require(actual[1:2] == [dict(event='handback-unresolved',
                                    device='block', session=sessions[0])],
                                    'launcher did not report the first quorum return as unresolved')
                            actual.pop(1)
                        if replace_pair:
                            require(len(actual) == 6 and all(item['opened'] >= actual[1]['closed'] for item in actual[4:]),
                                    'paired rebind lost the durable generation floor')
                            actual = actual[3:]
                        healthy = (() if paired and file_sync_loss else (0,) if file_fault
                                   else (1,) if block_fault else (0, 1))
                        require(len(actual) == 1 + len(healthy) and actual[0] == dict(event='admitted',
                                block=sessions[0], file=sessions[1]), 'wrong launcher admission report')
                        if paired and healthy:
                            require(actual[1]['closed'] == actual[2]['closed'], 'paired export returned different roots')
                        for index, report in zip(healthy, actual[1:], strict=True):
                            name, successor = ('block', 'file')[index], sessions[index]
                            token = attachments[index][3]
                            floor = ROOT.unpack(token)[0] if token is not None else 1
                            event = 'guest-loss-handback' if name == 'file' and file_guest_loss else 'handback'
                            require(report['event'] == event and report['device'] == name and
                                    report['session'] == successor and report['closed'] >= report['opened'] >= floor,
                                    'wrong launcher handback report')
                        if block_ranges is not None:
                            require((actual[1]['discard'], actual[1]['write_zeroes']) == block_ranges,
                                    'unexpected stable block range dispatches')
                        return actual
                    for (child, setup, _, token), successor in zip(owners, sessions, strict=True):
                        require(child.wait(timeout=120) == 0, 'recovered owner did not export')
                        expected = ROOT.unpack(token)[0] if token is not None else 1
                        granted, opened, closed, *_ = REPORT.unpack(receive(setup, REPORT.size))
                        require(granted == successor and closed >= opened >= expected and not setup.recv(1),
                                'invalid recovered session return')
                    break
                require(all(child is None or child.poll() is None for child, *_ in owners),
                        'unexpected owner exit')
                require(model.poll() is None, f'unexpected card model exit: {model.returncode}')
                require(vm.poll() is None, f'unexpected Linux exit: {vm.returncode}')
                require(broker is None or broker.poll() is None, 'unexpected serial broker exit')
                require(time.monotonic() < until, 'recovery guest timed out')
                time.sleep(0.1)
        finally:
            sys.stdout.buffer.write(os.pread(serial.fileno(), 1 << 20, 0))
            sys.stdout.buffer.flush()
            if broker_errors is not None:
                sys.stderr.buffer.write(os.pread(broker_errors.fileno(), 65536, 0))
            for _, _, errors, _ in owners:
                errors.seek(0)
                sys.stderr.buffer.write(errors.read())


def approve(peer, selection, root, history, member, retired):
    before = history.read_bytes(), member_state(member)
    wire, ethernet = socket.socketpair(type=socket.SOCK_SEQPACKET)
    with wire, ethernet:
        refused(peer, history, selection, root, b'unresolved attachment handback', ethernet)
        refused(peer, history, dict(selection, retired_session=retired - 1), root,
                b'exact retired session', ethernet)
        selection = dict(selection, retired_session=retired)
        # Same generation, different root is not permission. Neither an
        # old session nor a refused approval may advance the history.
        board, local = socket.socketpair()
        with board, local, manager(peer, history, selection, root, local, ethernet) as (child, setup, errors):
            local.close()
            setup.settimeout(120)
            board.settimeout(120)
            token = receive(setup, ROOT.size)
            generation, digest = ROOT.unpack(token)
            setup.sendall(ROOT.pack(generation, bytes([digest[0] ^ 1]) + digest[1:]))
            require(not board.recv(1), 'wrong root sent a grant')
            require(child.wait(timeout=120) != 0 and not setup.recv(1), 'wrong root reported success')
            errors.seek(0)
            require(b'recovery root not confirmed' in errors.read(), 'unexpected root refusal')
        require(before == (history.read_bytes(), member_state(member)),
                'refused recovery modified history or media')
        return selection, root, history, token


def run(kernel, initrd, card, peer, cli):
    require(os.geteuid() != 0 and os.access('/dev/kvm', os.W_OK), 'need unprivileged KVM')
    with tempfile.TemporaryDirectory() as work:
        fresh, members = [], []
        for files in (False, True):
            directory = Path(work) / ('file' if files else 'block')
            directory.mkdir(mode=0o700)
            selection, root, member = provision(cli, directory, files)
            history = directory / 'history'
            enroll(history, selection, 0)
            fresh.append((selection, root, history, None))
            members.append(member)
        run_guest(kernel, initrd, card, peer, fresh, 'recovery-write', 1, None, cut=True)
        successors = [approve(peer, selection, root, history, member, 1)
                      for (selection, root, history, _), member in zip(fresh, members)]
        print('PASSED unresolved restart, stale session and wrong root refusal on both devices', flush=True)
        run_guest(kernel, initrd, card, peer, successors, 'recovery-read', 2,
                  b'PASSED Linux card reads after real owner loss')


if __name__ == '__main__':
    run(*sys.argv[1:])
