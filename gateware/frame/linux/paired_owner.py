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

from manager import binding, receive, resume, save


def run(peer, mapping, ports, fences, serial, root, emit, serve):
    with ExitStack() as stack:
        control, local = socket.socketpair()
        stack.enter_context(control)
        stack.enter_context(local)
        control.settimeout(120)
        channels, drain, admitted = [], [], []
        for selection, history, ethernet, _, _ in ports:
            state = stack.enter_context(history.open('r+b'))
            fd = state.fileno()
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            identity = binding(selection)
            session, floor = resume(fd, identity, None)
            floor = max(floor, selection['minimum_generation'])
            payload = json.dumps(dict(selection, session=session, minimum_generation=floor)).encode()
            if not 1 <= len(payload) <= 65536:
                raise ValueError('invalid paired selection length')
            key = os.urandom(32)
            admitted.append((fd, identity, session, floor, payload, key))
            parent, child = socket.socketpair()
            channels.append(stack.enter_context(parent))
            drain.append(stack.enter_context(child))
        worker = sp.Popen([peer, '--paired'], stdin=sp.DEVNULL, stdout=local)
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
            ready = [receive(control, 37) for _ in ports]
            opened, = struct.unpack('<Q', ready[0][:8])
            if ready[0][:8] != ready[1][:8] or any(opened < pin[3] for pin in admitted):
                raise ValueError('regressed or inconsistent paired opening pin')
            grants = []
            for (fd, identity, session, _, _, key), record in zip(admitted, ready, strict=True):
                save(fd, identity, session, opened, True)
                grants.append(record + struct.pack('<Q', session) + key)

            pending = []

            def handed_back(key, session, opening):
                pending.append((key, session, opening))

            serve(serial, mapping, channels, fences, paired_grants=grants,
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
        except BaseException:
            if worker.poll() is None:
                worker.kill()
            worker.wait()
            raise
