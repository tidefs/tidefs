# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One Pool worker, two independently enrolled attachment histories."""

import array
import fcntl
import json
import os
import socket
import struct
import subprocess as sp
from contextlib import ExitStack

from manager import ROOT, binding, load_history, receive, save


def run(peer, mapping, ports, fences, serial, root, emit, serve, probe, replace=False):
    with ExitStack() as stack:
        histories = []
        for selection, history, _, _, _ in ports:
            state = stack.enter_context(history.open('r+b'))
            fd = state.fileno()
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            histories.append((fd, binding(selection)))
        prior, floor = None, 0
        while True:
            with ExitStack() as epoch:
                returned = serve_once(epoch, peer, mapping, ports, histories, fences, serial,
                                      root, emit, serve, probe, prior, floor)
            if not replace:
                return
            # Both clean records are durable and still locked. Do not retain
            # the Pool import while waiting for the platform to request reopen.
            command = os.read(fences, 1)
            if not command:
                return
            if command != b'P':
                raise ValueError('expected paired successor request after both handbacks')
            prior, floor = returned


def serve_once(stack, peer, mapping, ports, histories, fences, serial, root, emit, serve,
               probe, prior, prior_floor):
    approved = ports[0][-1] if prior is None else None
    recovering = probe or approved is not None
    control, local = socket.socketpair()
    stack.enter_context(control)
    stack.enter_context(local)
    control.settimeout(120)
    channels, drain, admitted = [], [], []
    any_busy = False
    for index, ((selection, *_), (fd, identity)) in enumerate(zip(ports, histories, strict=True)):
        last, floor, busy = load_history(fd, identity)
        if recovering:
            if selection['retired_session'] != last:
                raise ValueError('paired recovery requires the exact recorded sessions')
        elif busy:
            raise ValueError('unresolved paired attachment handback')
        if prior is not None and (last != prior[index] or floor != prior_floor):
            raise ValueError('paired history changed since handback')
        any_busy |= busy
        if last == (1 << 64) - 1:
            raise ValueError('attachment sessions exhausted')
        session = last + 1
        floor = max(floor, selection['minimum_generation'])
        fields = dict(selection, session=session, minimum_generation=floor, recovery=recovering)
        fields.pop('retired_session', None)
        payload = json.dumps(fields).encode()
        if not 1 <= len(payload) <= 65536:
            raise ValueError('invalid paired selection length')
        key = os.urandom(32)
        admitted.append((fd, identity, session, floor, payload, key))
        parent, child = socket.socketpair()
        channels.append(stack.enter_context(parent))
        drain.append(stack.enter_context(child))
    if recovering and not any_busy:
        raise ValueError('paired recovery requires an unresolved attachment')
    worker = sp.Popen([peer, '--paired-probe' if probe else '--paired'], stdin=sp.DEVNULL, stdout=local)
    try:
        local.close()
        fds = array.array('i', [entry[2] for entry in ports] + [sock.fileno() for sock in drain])
        if control.sendmsg([b'P'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, fds)]) != 1:
            raise OSError('short paired descriptor transfer')
        for sock in drain:
            sock.close()
        for _, _, _, _, payload, key in admitted:
            control.sendall(struct.pack('<I', len(payload)) + payload + key)
        control.sendall(root)
        if recovering:
            candidate = receive(control, ROOT.size)
            generation, digest = ROOT.unpack(candidate)
            if any(generation < pin[3] for pin in admitted):
                raise ValueError('regressed paired recovery root')
            if probe:
                if worker.wait(timeout=120) or control.recv(1):
                    raise ValueError('failed paired root probe')
                emit('recovery_candidate', generation=generation, digest=digest.hex())
                return
            if candidate != approved:
                raise ValueError('paired recovery root differs from approval')
            control.sendall(candidate)
        ready = [receive(control, 37) for _ in ports]
        opened, = struct.unpack('<Q', ready[0][:8])
        if (ready[0][:8] != ready[1][:8] or any(opened < pin[3] for pin in admitted)
                or (recovering and opened < generation)):
            raise ValueError('regressed or inconsistent paired opening pin')
        grants = []
        for (fd, identity, session, _, _, key), record in zip(admitted, ready, strict=True):
            save(fd, identity, session, opened, True)
            grants.append(record + struct.pack('<Q', session) + key)
        pending = []
        def handed_back(key, session, opening):
            pending.append((key, session, opening))
        serve(serial, mapping, channels, fences, paired_grants=grants, paired_prior=prior,
              admitted=lambda numbers: emit('admitted', block=numbers[0], file=numbers[1]),
              handed_back=handed_back)
        closed, = struct.unpack('<Q', receive(control, 8))
        if worker.wait(timeout=120) or control.recv(1) or closed < opened or len(pending) != 2:
            raise ValueError('invalid paired owner return')
        for fd, identity, session, *_ in admitted:
            save(fd, identity, session, closed, False)
        for key, session, opening in pending:
            emit('handback', device='block' if key == ord('B') else 'file',
                 session=session, opened=opening, closed=closed)
        return tuple(pin[2] for pin in admitted), closed
    except BaseException:
        if worker.poll() is None:
            worker.kill()
        worker.wait()
        raise
