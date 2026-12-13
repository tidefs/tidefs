# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Test manager for one MAC. Only tidefsctl creates the backing objects."""

import hashlib
import json
import os
import select
import shutil
import socket
import struct
import subprocess as sp
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path
from uuid import UUID


def receive(sock, size):
    # A timed stream can return short reads even with MSG_WAITALL.
    data = bytearray()
    while len(data) < size:
        part = sock.recv(size - len(data))
        if not part:
            break
        data.extend(part)
    return bytes(data)


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def provision(cli, directory, files):
    member = directory / 'member'
    with member.open('xb') as disk:
        disk.truncate(128 << 20)
    root = os.urandom(32) if files else b''
    pool, name, kind, base = (('cardfs', 'home', 'filesystem', 3) if files else
                              ('cardblk', 'disk', 'volume', 1))

    def create(obj, target, *options):
        env = dict(os.environ, TMPDIR=str(directory))
        if files:
            env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = root.hex()
        command = [cli, obj, 'create', target, *options, '--json', '--devices', member]
        return json.loads(sp.check_output(command, env=env, stdin=sp.DEVNULL, timeout=120))

    label = create('pool', pool, '--file-devices', '--no-mount')
    require(label['state'] == 'EXPORTED' and label['pool_name'] == pool, 'bad Pool export')
    dataset = create(kind, pool + '/' + name, *([] if files else ['--size', '128KiB']))
    require(dataset['ok'] and dataset['name'] == name and dataset['pool'] == pool
            and dataset['type'] == kind, 'bad dataset selection')
    selection = dict(devices=[str(member)], pool=list(UUID(label['pool_guid']).bytes),
                     name=name, dataset=list(UUID(dataset['id']).bytes), minimum_generation=1,
                     card=[2, 0, 0, 0, 0, base], owner=[2, 0, 0, 0, 0, base + 1],
                     attachment=0x42 + files,
                     export={'Filesystem': dict(uid=0, gid=0)} if files else {'Volume': dict(read_only=False)})
    # Both admission probes need the supervisor's runtime directory before
    # writable activation. Never reuse another test's metadata directory.
    runtime = Path('/run/tidefs/pools') / UUID(label['pool_guid']).hex
    runtime.mkdir(mode=0o700)
    return selection, root, member


@contextmanager
def worker(peer, selection, root, session):
    # Only the owner reads the inherited Ethernet descriptor. Each worker
    # receives a separate private stream; the board never sees the root key.
    message = json.dumps(dict(selection, session=session)).encode()
    key = os.urandom(32)
    parent, local = socket.socketpair()
    with parent, local, tempfile.TemporaryFile() as errors:
        child = sp.Popen([peer], stdout=local, stderr=errors)
        local.close()
        parent.settimeout(120)
        try:
            parent.sendall(struct.pack('<I', len(message)) + message + key + root)
            yield child, parent, key, errors
        finally:
            parent.close()
            if child.poll() is None:
                child.kill()
            child.wait()


def refusal(child, errors, expected):
    require(child.wait(timeout=120) != 0, 'unexpected clean handback')
    errors.seek(0)
    log = errors.read()
    if expected not in log:
        sys.stderr.buffer.write(log)
        raise SystemExit('wrong owner refusal')


def member_state(member):
    with member.open('rb') as disk:
        return member.stat().st_mtime_ns, hashlib.file_digest(disk, 'sha256').digest()


def manage(peer, cli, directory, kind):
    files = kind == 'file'
    selection, root, member = provision(cli, directory, files)
    older = directory / 'older'
    if files:
        shutil.copyfile(member, older)
    counts = [0] * 5
    with socket.socket(fileno=1) as board:
        for session in (1, 2):
            read_only = not files and session == 2
            if read_only:
                # No worker holds the Pool while the operator changes access.
                command = [cli, 'volume', 'set', 'cardblk/disk', 'access.readonly=on',
                           '--json', '--devices', member]
                result = json.loads(sp.check_output(command, stdin=sp.DEVNULL, timeout=120,
                                                    env=dict(os.environ, TMPDIR=str(directory))))
                require(result['ok'], 'failed to make volume read-only')
                before = member_state(member)
                with worker(peer, selection, root, session) as (child, control, _, errors):
                    require(not control.recv(1), 'granted a stale writer')
                    refusal(child, errors, b'wrong volume access mode')
                selection['export']['Volume']['read_only'] = True
            if files and session == 2:
                # The previous worker is gone. Keep both identities, but
                # substitute the pre-write member at exactly the same path.
                current = directory / 'current'
                member.rename(current)
                older.rename(member)
                with worker(peer, selection, root, session) as (child, control, _, errors):
                    require(not control.recv(1), 'granted a stale filesystem')
                    refusal(child, errors, b'regressed Pool generation')
                current.replace(member)
                print('PASSED pre-write filesystem refused before grant', file=sys.stderr)
            with worker(peer, selection, root, session) as (child, control, key, errors):
                ready = receive(control, 37)
                if len(ready) != 37:
                    child.wait(timeout=120)
                    errors.seek(0)
                    sys.stderr.buffer.write(errors.read())
                    raise SystemExit('missing ready record')
                opened, sectors = struct.unpack_from('<QQ', ready)
                require(ready[36] == read_only and opened >= selection['minimum_generation'] and
                        sectors == (0 if files else 256), 'bad attachment')
                board.sendall(ready + key)
                # Worker EOF or output before D is a failure, never a new grant.
                readable, _, _ = select.select([board, control], [], [])
                if control in readable:
                    errors.seek(0)
                    sys.stderr.buffer.write(errors.read())
                    raise SystemExit('storage owner stopped before drain')
                if board.recv(1) != b'D':
                    control.close()
                    refusal(child, errors, b'card disconnected before handback')
                    raise SystemExit('card disconnected before handback')
                control.sendall(b'D')
                record = receive(control, 48)
                require(child.wait(timeout=120) == 0 and len(record) == 48 and not control.recv(1),
                        'missing clean owner return')
                closed, *ops = struct.unpack('<6Q', record)
                require(closed >= opened, 'regressed handback')
                writes = ops[0 if files else 1]
                require(session == 1 or writes == 0, 'replacement replayed a write')
                counts = [a + b for a, b in zip(counts, ops)]
                if read_only:
                    require(opened == closed and before == member_state(member),
                            'read-only service changed the Pool')
                    print('PASSED stale writer refused, read-only member unchanged', file=sys.stderr)
                selection['minimum_generation'] = closed
            print(f'{kind} worker {child.pid}: session {session} generation {opened} -> {closed}, '
                  f'writes {writes}', file=sys.stderr)
    if files:
        require(counts[0] == 1 and all(counts), 'wrong write/barrier/forget counts')
    else:
        require(counts[0] and counts[1] == 4 and counts[2], 'wrong read/write/flush counts')
    print(f'PASSED Linux named Pool {kind} reopen, dispatches {counts}', file=sys.stderr)


if __name__ == '__main__':
    require(os.geteuid() != 0 and len(sys.argv) == 5 and sys.argv[4] in ('block', 'file'),
            'expected an unprivileged test manager')
    manage(sys.argv[1], sys.argv[2], Path(sys.argv[3]), sys.argv[4])
