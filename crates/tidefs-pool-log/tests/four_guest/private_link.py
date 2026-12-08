# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Private guest Ethernet fixture; no host interface, NAT or packet capture.

Usage: python3 private_link.py [--partition | --restart | --rxe-flight | --rxe-no-send | --rxe-loss | --holder-saved | --holder-drained | --holder-pinned] BOOT KERNEL IMAGE_DIR NEW_LOG_DIR
BOOT takes kernel, initrd, inherited datagram FD, MAC. Its stdin/stdout are
one VM's serial console. IMAGE_DIR contains guest1.gz through guest4.gz (also guest5.gz for RXE or holder restart). Holder restart needs guest5-reopen.gz.
"""
import collections
from contextlib import ExitStack
import os
from pathlib import Path
import re
import selectors
import signal
import socket
import subprocess
import sys
import time


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def kill_owned(proc):
    if proc.poll() is None:
        proc.kill()
    return proc.wait(timeout=5)


def run(boot, kernel, images, out, partition=None, restart=None, rxe=None, holder=None):
    out.mkdir(mode=0o700, exist_ok=False)
    ports, procs, logs, partial, boot_ids = {}, {}, {}, {}, {}
    listening, stopped = set(), []
    traffic = collections.Counter()
    macs = {i: bytes((2, 0, 0, 0, 9, i)) for i in range(1, 6 if (rxe or holder) else 5)}
    endpoints = rxe or holder
    client_done = client_passed = False
    pending_link = None
    pending_stop = None
    pending_power = None
    with ExitStack() as stack:
        sel = stack.enter_context(selectors.DefaultSelector())
        def spawn(i, reopening=False):
            mac = macs[i]
            suffix = '-reopen' if reopening else ''
            end, wire = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
            with end:
                ports[i] = stack.enter_context(wire)
                logs[i] = stack.enter_context((out / f'guest{i}{suffix}.log').open('xb'))
                partial[i] = b''
                cmd = [boot, kernel, images / f'guest{i}{suffix}.gz', str(end.fileno()), mac.hex(':')]
                if restart and i != 4:
                    cmd.append(restart.disk(out, i, reopening))
                if holder and i == 5:
                    cmd.append(holder.disk(out, reopening))
                proc = subprocess.Popen(cmd, pass_fds=(end.fileno(),), stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
                procs[i] = proc
                stack.callback(proc.stdin.close)
                stack.callback(proc.stdout.close)
                stack.callback(kill_owned, proc)
            sel.register(wire, selectors.EVENT_READ, ('wire', i))
            sel.register(proc.stdout, selectors.EVENT_READ, ('console', i))

        def stop_owned(i):
            require(i not in stopped and procs[i].poll() is None, 'guest already stopped')
            sel.unregister(ports[i])
            sel.unregister(procs[i].stdout)
            require(kill_owned(procs[i]) == -signal.SIGKILL, 'did not reap guest')
            stopped.append(i)
            ports[i].close()
            listening.discard(i)

        def start_again(i):
            require(i in stopped, 'reopening a live guest')
            spawn(i, True)
            stopped.remove(i)

        def tell_writer(msg):
            procs[4].stdin.write(msg + b'\n')
            procs[4].stdin.flush()

        for i in macs:
            spawn(i)

        deadline = time.monotonic() + 130
        while True:
            require(time.monotonic() < deadline, 'guest fixture deadline expired')
            if holder:
                holder.start_cut(listening, tell_writer)
            if pending_power and (pending_power[0] != 'OFF' or listening == {1, 2, 3}):
                action, n = pending_power
                restart.change(action, n, stop_owned, start_again)
                tell_writer(f'POWERED {action} {n}'.encode())
                pending_power = None
            if pending_link and listening == {1, 2, 3}:
                require(all(p.poll() is None for p in procs.values()), 'link change with a dead guest')
                action, n = pending_link
                partition.change(action, n)
                procs[4].stdin.write(f'LINKED {action} {n}\n'.encode())
                procs[4].stdin.flush()
                pending_link = None
            if pending_stop is not None and listening == {1, 2, 3} and (
                    rxe is None or len(set(boot_ids.values())) == 5):
                n = pending_stop
                if n == 4:
                    require(all(p.poll() is None for p in procs.values()), 'source cut with a dead guest')
                    stop_owned(4)
                    procs[5].stdin.write(b'SOURCE-REAPED\n')
                    procs[5].stdin.flush()
                else:
                    require(procs[n].poll() is None, 'selected voter already dead')
                    sel.unregister(ports[n])
                    require(kill_owned(procs[n]) == -signal.SIGKILL, 'VM runner not reaped by SIGKILL')
                    stopped.append(n)  # Disconnect the port before confirming the stop.
                    procs[4].stdin.write(f'STOPPED {n}\n'.encode())
                    procs[4].stdin.flush()
                pending_stop = None
            for key, _ in sel.select(0.1):
                kind, i = key.data
                if (restart or holder or rxe and rxe.loss) and (i in stopped or key.fileobj is not (ports[i] if kind == 'wire' else procs[i].stdout)):
                    continue  # Discard stale events from a reaped VM.
                if kind == 'wire':
                    # A stop may retire this descriptor in the same selector batch.
                    if i in stopped or client_done or (endpoints and i in endpoints.done):
                        continue
                    frame = ports[i].recv(65535)
                    if len(frame) < 14:
                        continue
                    for j, mac in macs.items():
                        if endpoints and j in endpoints.done:
                            continue
                        if j != i and j not in stopped and (frame[0] & 1 or frame[:6] == mac):
                            if partition and partition.drop(i, j):
                                continue
                            ports[j].send(frame)
                            if rxe:
                                rxe.observe(len(stopped), i, j, frame)
                            # IPv4 TCP to the fixture's Raft or holder service.
                            if frame[12:14] == b'\x08\x00' and len(frame) >= 38 and frame[23] == 6:
                                off = 14 + (frame[14] & 15) * 4
                                src = int.from_bytes(frame[off:off+2], 'big')
                                dst = int.from_bytes(frame[off+2:off+4], 'big')
                                for svc in (19201, 19202):
                                    if svc in (src, dst):
                                        profile = partition or restart or holder
                                        traffic[profile.phase if profile else len(stopped), i, j, svc] += 1
                    continue
                chunk = os.read(key.fd, 65536)
                if not chunk:
                    sel.unregister(key.fileobj)
                    if holder and i in (4, 5):
                        require(procs[i].wait(timeout=5) == 0 and i in holder.passed and i in holder.done,
                                f'holder disk guest {i} failed (inspect console)')
                        holder.exited.add(i)
                        if holder.exited == {4, 5}:
                            holder.check(stopped, traffic)
                            return
                        continue
                    if rxe and i in (4, 5):
                        require(procs[i].wait(timeout=5) == 0 and i in rxe.done and i in rxe.passed,
                                f'RDMA guest {i} failed (inspect its console)')
                        rxe.exited.add(i)
                        if rxe.exited == ({5} if rxe.loss else {4, 5}):
                            rxe.check(boot_ids, stopped, traffic)
                            return
                        continue
                    if i == 4:
                        require(procs[i].wait(timeout=5) == 0 and client_done and client_passed,
                                'client guest failed (inspect its console)')
                        if restart:
                            require(not stopped, "not all voters reopened")
                            restart.check(traffic)
                            return
                        if partition:
                            require(not stopped and len(set(boot_ids.values())) == 4,
                                    'unexpected stop or missing distinct boots')
                            partition.check(traffic)
                            return
                        require(len(stopped) == 2 and len(set(boot_ids.values())) == 4,
                                'missing VM stop or independent boot IDs')
                        # A healthy follower can reply without initiating a connection.
                        seen = {a for (phase, a, b, svc) in traffic
                                if svc == 19201 and a <= 3 and b <= 3}
                        require(seen == {1, 2, 3}, 'missing inter-voter TCP participation')
                        x, y = sorted({1, 2, 3} - {stopped[0]})
                        require(traffic[1, x, y, 19201] and traffic[1, y, x, 19201],
                                'no bidirectional Raft traffic on the surviving pair')
                        last, = {1, 2, 3} - set(stopped)
                        require(traffic[2, 4, last, 19202] and traffic[2, last, 4, 19202],
                                'sole voter did not exchange service traffic with the holder')
                        print('four separate boots; stopped slots', stopped,
                              '; packets (stop count, source, destination, port):', dict(traffic))
                        return
                    require(i in stopped, f'voter {i} exited unexpectedly')
                    continue
                logs[i].write(chunk)
                logs[i].flush()
                *lines, partial[i] = (partial[i] + chunk).split(b'\n')
                require(len(partial[i]) < 65536, 'overlong console line')
                for line in lines:
                    line = line.rstrip(b'\r')
                    if m := re.fullmatch(rb'S9-BOOT-ID=([a-f0-9-]{36})', line):
                        boot_ids[i] = m[1]
                        if holder:
                            holder.record_boot(i, m[1])
                        if restart:
                            restart.record_boot(i, m[1])
                    if line == f'S9-VOTER-LISTEN {i}'.encode() and i <= 3:
                        listening.add(i)
                    if holder and i in (4, 5):
                        holder.console(i, line, listening, stop_owned, start_again, tell_writer)
                        continue
                    if rxe and i in (4, 5):
                        if i == 4 and line == b'S9-KILL-SOURCE':
                            require(rxe.loss and not stopped and pending_stop is None,
                                    'unexpected source kill')
                            # Quorum may prepare the transfer before the third
                            # guest has announced its listener. Keep forwarding.
                            pending_stop = 4
                            continue
                        if i == 4 and line == b'S9-FLIGHT-CLOSED':
                            procs[4].stdin.write(rxe.source_step(len(stopped)) + b'\n')
                            procs[4].stdin.flush()
                        if i == 5 and line == b'S9-SINK-RETURNED':
                            require(len(stopped) == 1 and not rxe.returned, 'unexpected sink milestone')
                            rxe.returned = True
                            procs[4].stdin.write(b'SINK-RETURNED\n')
                            procs[4].stdin.flush()
                        if line.startswith(b'five guests:'):
                            print(line.decode(), flush=True)
                        if line.startswith(b'test result: ok. 1 passed;'):
                            rxe.passed.add(i)
                        if line == b'S9-QUORUM-EXIT=0':
                            rxe.done.add(i)
                    if i != 4:
                        continue
                    if line.startswith(b'four guests:'):
                        print(line.decode(), flush=True)
                    if m := re.fullmatch(rb'S9-POWER (OFF|ONE|REST) ([1-3])', line):
                        require(restart is not None and pending_power is None,
                                'unexpected power control')
                        pending_power = m[1].decode(), int(m[2])
                    if m := re.fullmatch(rb'S9-LINK (CUT|ROTATE|HEAL) ([1-3])', line):
                        require(partition is not None and pending_link is None, 'unexpected link request')
                        # Two voters can elect before the third has even opened its listener.
                        # Keep forwarding and reading consoles; do not cut or ACK early.
                        pending_link = m[1].decode(), int(m[2])
                        if listening != {1, 2, 3}:
                            print('waiting for voter listeners:', sorted({1, 2, 3} - listening), flush=True)
                    if m := re.fullmatch(rb'S9-STOP-VOTER ([1-3])', line):
                        require(not (partition or restart or rxe and rxe.loss), 'unexpected VM stop')
                        n = int(m[1])
                        require(pending_stop is None and n not in stopped and len(stopped) < (1 if rxe else 2),
                                'unexpected or repeated VM stop request')
                        pending_stop = n
                    if rxe:
                        continue
                    client_done |= line == b'S9-QUORUM-EXIT=0'
                    client_passed |= line.startswith(b'test result: ok. 1 passed;')


if __name__ == '__main__':
    args = sys.argv[1:]
    profile = restart = rxe = holder = None
    if args[:1] == ['--partition']:
        from partition_links import Partition
        profile = Partition()
        args = args[1:]
    elif args[:1] == ['--restart']:
        from restart_disks import Restart
        restart = Restart()
        args = args[1:]
    elif args[:1] in (['--rxe-flight'], ['--rxe-no-send'], ['--rxe-loss']):
        from rxe_link import RxeLink
        rxe = RxeLink(no_send=args[0] == '--rxe-no-send', loss=args[0] == '--rxe-loss')
        args = args[1:]
    elif args[:1] in (['--holder-saved'], ['--holder-drained'], ['--holder-pinned']):
        from holder_restart import HolderRestart
        holder = HolderRestart(args[0].removeprefix('--holder-').upper().encode())
        args = args[1:]
    if len(args) != 4:
        sys.exit(__doc__)
    run(*(Path(x).resolve() for x in args), partition=profile, restart=restart, rxe=rxe, holder=holder)
