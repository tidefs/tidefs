# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One local handoff for a named card owner. No frame or guest data path."""

import fcntl
import hashlib
import json
import os
import select
import signal
import socket
import stat
import struct
import subprocess as sp
import sys
from contextlib import contextmanager
from pathlib import Path


STATE = struct.Struct('<QQB')  # last session, generation, unresolved
ROOT = struct.Struct('<Q32s')  # exact selected generation and canonical root digest
REPORT = struct.Struct('<8Q')  # session, opened, closed, five dispatch counts
QUORUM_GRANT = struct.Struct('<16sQQ')  # holder ID, incarnation, quorum grant


def receive(sock, size):
    data = bytearray()
    while len(data) < size:
        part = sock.recv(size - len(data))
        if not part:
            raise EOFError('short management record')
        data.extend(part)
    return bytes(data)


@contextmanager
def start_manager(peer, path, selection, root, board, ethernet, stderr=None, peer_args=()):
    message = json.dumps(selection).encode()
    if not 1 <= len(message) <= 65536:
        raise ValueError('invalid selection length')
    parent, local = socket.socketpair()
    with parent, local:
        args = [sys.executable, '-EsB', Path(__file__).with_name('manager.py'), peer, path,
                str(local.fileno()), *peer_args]
        child = sp.Popen(args, stdin=ethernet, stdout=board, stderr=stderr,
                         pass_fds=(local.fileno(),), start_new_session=True)
        local.close()
        parent.settimeout(120)
        try:
            parent.sendall(struct.pack('<I', len(message)) + message + root)
            yield child, parent
        finally:
            parent.close()
            # Reap the session, not just its manager. A blocked worker
            # must not retain import custody after its manager is stopped.
            if child.returncode != 0:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            child.wait()


def binding(selection):
    # The roster, path, mode and minimum generation can change between
    # imports. Never move a history to a different dataset or attachment.
    kind, = selection['export']
    fields = [selection[k] for k in ('card', 'owner', 'attachment', 'pool', 'dataset')]
    if kind in ('QuorumFilesystem', 'QuorumVolume'):
        fields.append(selection['export'][kind]['authority'])
    return json.dumps(['TideFS card handoff 1', kind, *fields], separators=(',', ':')).encode()


def save(fd, identity, session, generation, busy, grant=b''):
    if not generation:
        raise ValueError('zero generation')
    body = STATE.pack(session, generation, busy) + grant
    record = body + hashlib.sha256(identity + body).digest()
    # One fixed inode for the lock and both states. A torn record stops
    # admission; never fall back to an older clean copy.
    if os.pwrite(fd, record, 0) != len(record):
        raise OSError('short handoff write')
    os.fsync(fd)


def enroll(path, selection, last):
    """Provision once in a trusted, durable directory, never on restart."""
    with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600), 'r+b') as state:
        fcntl.flock(state, fcntl.LOCK_EX | fcntl.LOCK_NB)
        save(state.fileno(), binding(selection), last, selection['minimum_generation'], False)
        directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)


def read_history(fd, identity):
    record = os.pread(fd, STATE.size + QUORUM_GRANT.size + 33, 0)
    body, digest = record[:-32], record[-32:]
    if len(body) not in (STATE.size, STATE.size + QUORUM_GRANT.size) or digest != hashlib.sha256(identity + body).digest():
        raise ValueError('damaged or mismatched attachment history')
    last, floor, busy = STATE.unpack_from(body)
    if busy not in (0, 1) or floor == 0:
        raise ValueError('invalid attachment history')
    grant = body[STATE.size:]
    if grant and not (last and valid_quorum_grant(grant)):
        raise ValueError('invalid quorum grant in attachment history')
    return last, floor, bool(busy), grant


def load_history(fd, identity):
    last, floor, busy, _ = read_history(fd, identity)
    return last, floor, bool(busy)


def valid_quorum_grant(raw):
    holder, incarnation, grant = QUORUM_GRANT.unpack(raw)
    return any(holder) and incarnation != 0 and grant != 0


def recover_return(path, selection, session, peer, peer_args):
    identity = binding(selection)
    with os.fdopen(os.open(path, os.O_RDWR | os.O_NOFOLLOW), 'r+b') as state:
        fd = state.fileno()
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise ValueError('expected a private enrolled history')
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        last, floor, busy, grant = read_history(fd, identity)
        if not busy or last != session or not grant:
            raise ValueError('no recorded quorum grant for this session')
        export, = selection['export'].values()
        authority = bytes(export['authority'])
        request = bytes(selection['pool']) + bytes(selection['dataset']) + authority + grant + struct.pack('<Q', floor)
        receipt = sp.run([peer, *peer_args, '--recover-return'],
                         input=request, stdout=sp.PIPE, check=True, timeout=120).stdout
        closed, = struct.unpack('<Q', receipt)
        if closed <= floor:
            raise ValueError('non-advancing quorum return')
        save(fd, identity, last, closed, False, grant)
        return closed


def resume(fd, identity, retired):
    last, floor, busy = load_history(fd, identity)
    if busy and retired is None:
        raise ValueError('unresolved attachment handback')
    if retired is not None and (busy != 1 or type(retired) is not int or retired != last):
        raise ValueError('recovery requires the exact retired session')
    if last == (1 << 64) - 1:
        raise ValueError('attachment sessions exhausted')
    return last + 1, floor


@contextmanager
def locked_history_reader(path):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), 'rb') as state:
        fd = state.fileno()
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise ValueError('expected a private enrolled history')
        fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
        yield fd


def inspect_history(path, selection):
    with locked_history_reader(path) as fd:
        return load_history(fd, binding(selection))


def check_idle_history(path, selection):
    with locked_history_reader(path) as fd:
        resume(fd, binding(selection), None)


def serve(peer, path, board, setup, selection, root, peer_args=()):
    # The trusted supervisor certifies the prior card and DMA are isolated.
    # Never accept a default session or a hint from a guest or the MAC.
    retired = selection.pop('retired_session', None)
    kind, = selection['export']
    quorum = kind in ('QuorumFilesystem', 'QuorumVolume')
    if quorum != bool(peer_args) or (quorum and retired is not None):
        raise ValueError('quorum history requires a quorum owner and does not accept local recovery')
    identity = binding(selection)
    with path.open('r+b') as state:
        try:
            fcntl.flock(state, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise OSError('attachment already managed') from None
        fd = state.fileno()
        session, saved = resume(fd, identity, retired)
        floor = max(saved, selection['minimum_generation'])
        message = json.dumps(dict(selection, session=session, minimum_generation=floor,
                                  recovery=retired is not None)).encode()
        if len(message) > 65536:
            raise ValueError('oversized selection')
        key = os.urandom(32)
        control, local = socket.socketpair()
        with control, local, sp.Popen([peer, *peer_args], stdout=local) as child:
            local.close()
            control.settimeout(120)
            try:
                control.sendall(struct.pack('<I', len(message)) + message + key + root)
                if retired is not None:
                    candidate = receive(control, ROOT.size)
                    selected, _ = ROOT.unpack(candidate)
                    if selected < floor:
                        raise ValueError('regressed recovery root')
                    setup.settimeout(120)
                    setup.sendall(candidate)
                    if receive(setup, ROOT.size) != candidate:
                        raise ValueError('recovery root not confirmed')
                    control.sendall(candidate)
                    floor = selected
                ready = receive(control, 37)
                opened, = struct.unpack_from('<Q', ready)
                if opened < floor:
                    raise ValueError('regressed opening pin')
                if kind == 'QuorumVolume' and ready[36] != 2:
                    raise ValueError('quorum volume requires single-block geometry')
                grant = b''
                if quorum:
                    grant = receive(control, QUORUM_GRANT.size)
                    if not valid_quorum_grant(grant):
                        raise ValueError('invalid quorum grant identity')
                save(fd, identity, session, opened, True, grant)
                board.sendall(ready + struct.pack('<Q', session) + key)
                identity_sent = False
                started = kind != 'QuorumVolume'
                while True:
                    readable, _, _ = select.select([board, control], [], [])
                    if control in readable:
                        raise OSError('storage owner stopped before drain')
                    action = board.recv(1)
                    if not started and action == b'S':
                        control.sendall(action)
                        started = True
                        continue
                    if action != b'I':
                        break
                    if identity_sent:
                        raise OSError('duplicate attachment identity request')
                    board.sendall(hashlib.sha256(identity).digest())
                    identity_sent = True
                unused = not started and action == b'A'
                guest_lost = kind == 'QuorumFilesystem' and action == b'X'
                clean = started and (action == b'D' or (identity_sent and action == b'C'))
                if not (unused or guest_lost or clean):
                    control.close()
                    if child.wait(timeout=120) == 0:
                        raise OSError('worker accepted missing drain')
                    raise OSError('missing card drain')
                control.sendall(action if unused or guest_lost else b'D')
                result = receive(control, 48)
                closed, = struct.unpack_from('<Q', result)
                if child.wait(timeout=120) or control.recv(1) or closed < opened or (quorum and closed == opened):
                    raise OSError('invalid owner return')
                if unused and result[8:] != bytes(40):
                    raise OSError('unused owner reported completed I/O')
                save(fd, identity, session, closed, False, grant)
                return struct.pack('<QQ', session, opened) + result, action == b'C'
            finally:
                if child.poll() is None:
                    child.kill()


if __name__ == '__main__':
    # Inherit Ethernet on stdin, the private board stream on stdout and
    # one private provisioning stream for the selection, root and report.
    if os.geteuid() == 0 or len(sys.argv) < 4:
        raise SystemExit('expected unprivileged manager with inherited ports')
    try:
        with socket.socket(fileno=1) as board, socket.socket(fileno=int(sys.argv[3])) as setup:
            size, = struct.unpack('<I', receive(setup, 4))
            if not 1 <= size <= 65536:
                raise ValueError('invalid selection length')
            selection = json.loads(receive(setup, size))
            root = receive(setup, 32) if 'Filesystem' in selection['export'] else b''
            report, confirm = serve(sys.argv[1], Path(sys.argv[2]), board, setup, selection, root, sys.argv[4:])
            if confirm:
                # The durable write and lock release precede this receipt.
                board.sendall(report)
            setup.sendall(report)
    except (OSError, EOFError, ValueError, sp.TimeoutExpired) as error:
        raise SystemExit(f'card manager: {error}') from None
