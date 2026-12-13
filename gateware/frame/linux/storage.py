# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Provision the Linux workload. Run a fresh local manager for every grant."""

import hashlib
import json
import os
import shutil
import socket
import struct
import subprocess as sp
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path
from uuid import UUID

from manager import REPORT, enroll, receive


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def command(cli, member, root, *args):
    env = dict(os.environ, TMPDIR=str(member.parent))
    if root:
        env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = root.hex()
    argv = [cli, *args, '--json', '--devices', member]
    return json.loads(sp.check_output(argv, env=env, stdin=sp.DEVNULL, timeout=120))


def provision(cli, directory, files):
    member = directory / 'member'
    with member.open('xb') as disk:
        disk.truncate(128 << 20)
    root = os.urandom(32) if files else b''
    pool, name, kind, base = (('cardfs', 'parent/home', 'filesystem', 3) if files else
                              ('cardblk', 'disk', 'volume', 1))

    label = command(cli, member, root, 'pool', 'create', pool, '--file-devices', '--no-mount')
    require(label['state'] == 'EXPORTED' and label['pool_name'] == pool, 'bad Pool export')
    if files:
        command(cli, member, root, 'filesystem', 'create', pool + '/parent', '--no-mount')
    options = ['--no-mount'] if files else ['--size', '128KiB']
    dataset = command(cli, member, root, kind, 'create', pool + '/' + name, *options)
    require(dataset['ok'] and dataset['name'] == name and dataset['pool'] == pool
            and dataset['type'] == kind, 'bad dataset selection')
    export = {'Filesystem': dict(uid=0, gid=0, read_only=False)} if files else {'Volume': dict(read_only=False)}
    selection = dict(devices=[str(member)], pool=list(UUID(label['pool_guid']).bytes),
                     name=name, dataset=list(UUID(dataset['id']).bytes), minimum_generation=1,
                     card=[2, 0, 0, 0, 0, base], owner=[2, 0, 0, 0, 0, base + 1],
                     attachment=0x42 + files, export=export)
    # Both admission probes need the supervisor's runtime directory before
    # writable activation. Never reuse another test's metadata directory.
    runtime = Path('/run/tidefs/pools') / UUID(label['pool_guid']).hex
    runtime.mkdir(mode=0o700)
    return selection, root, member


@contextmanager
def manager(peer, path, selection, root, board, ethernet=None):
    message = json.dumps(selection).encode()
    parent, local = socket.socketpair()
    with parent, local, tempfile.TemporaryFile() as errors:
        args = [sys.executable, '-B', Path(__file__).with_name('manager.py'), peer, path, str(local.fileno())]
        child = sp.Popen(args, stdin=ethernet, stdout=board, stderr=errors, pass_fds=(local.fileno(),))
        local.close()
        try:
            parent.sendall(struct.pack('<I', len(message)) + message + root)
            yield child, parent, errors
        finally:
            parent.close()
            if child.poll() is None:
                child.kill()
            child.wait()


def refused(peer, path, selection, root, expected, ethernet=None):
    # A refused attempt must not send even the first byte to the card.
    card, local = socket.socketpair()
    with card, local, manager(peer, path, selection, root, local, ethernet) as (child, report, errors):
        local.close()
        card.settimeout(120)
        require(not card.recv(1), 'grant on refused restart')
        require(child.wait(timeout=120) != 0 and not report.recv(1), 'unexpected handback')
        errors.seek(0)
        log = errors.read()
        if expected not in log:
            sys.stderr.buffer.write(log)
            raise SystemExit('wrong manager refusal')


def member_state(member):
    with member.open('rb') as disk:
        return member.stat().st_mtime_ns, hashlib.file_digest(disk, 'sha256').digest()


def manage(peer, cli, directory, kind):
    files = kind == 'file'
    selection, root, member = provision(cli, directory, files)
    history = directory / 'history'
    # Start above 32 bits. The card must use the supplied session, not
    # the number of times this driver has probed the function.
    last = (1 << 32) + int(files)
    enroll(history, selection, last)
    older = directory / 'older'
    shutil.copyfile(member, older)
    counts = [0] * 5
    with socket.socket(fileno=1) as board:
        for attempt in range(1, 4 if files else 3):
            if attempt == 2:
                # No generation or session from the previous grant is sent
                # to the next manager. Only its local record can reject this.
                current = directory / 'current'
                member.rename(current)
                older.rename(member)
                refused(peer, history, selection, root, b'regressed Pool generation')
                current.replace(member)
                print(f'PASSED pre-write {kind} refused after manager restart', file=sys.stderr)
            if files:
                selection['export']['Filesystem']['read_only'] = attempt == 2
            if files and attempt == 3:
                command(cli, member, root, 'filesystem', 'set', 'cardfs/parent', 'access.readonly=on')
            if not files and attempt == 2:
                resized = command(cli, member, root, 'volume', 'resize', 'cardblk/disk', '--size', '136KiB')
                require(resized['size'] == 136 * 1024 and resized['generation'] > closed,
                        'offline volume growth did not advance the Pool')
                selection['minimum_generation'] = resized['generation']
                command(cli, member, root, 'volume', 'set', 'cardblk/disk', 'access.readonly=on')
            if attempt > 1:
                before = member_state(member)
            if not files and attempt == 2:
                refused(peer, history, selection, root, b'wrong volume access mode')
                selection['export']['Volume']['read_only'] = True
            with manager(peer, history, selection, root, board) as (child, report, errors):
                if child.wait() != 0:
                    errors.seek(0)
                    sys.stderr.buffer.write(errors.read())
                    raise SystemExit('manager failed')
                session, opened, closed, *ops = REPORT.unpack(receive(report, REPORT.size))
                require(not report.recv(1) and session == last + attempt and closed >= opened,
                        'wrong manager handback')
                writes = ops[0 if files else 1]
                require(attempt == 1 or writes == 0, 'replacement replayed a write')
                counts = [a + b for a, b in zip(counts, ops)]
                if attempt > 1:
                    require(opened == closed and before == member_state(member),
                            'read-only service changed the Pool')
                    print(f'PASSED {kind} session {session} read-only member unchanged', file=sys.stderr)
            print(f'{kind} manager {child.pid}: session {session} generation {opened} -> {closed}, '
                  f'writes {writes}', file=sys.stderr)
    if files:
        require(counts[0] == 2 and all(counts), 'wrong write/barrier/forget counts')
    else:
        require(counts[0] and counts[1] == 4 and counts[2], 'wrong read/write/flush counts')
    print(f'PASSED Linux named Pool {kind} reopen, dispatches {counts}', file=sys.stderr)


if __name__ == '__main__':
    require(os.geteuid() != 0 and len(sys.argv) == 5 and sys.argv[4] in ('block', 'file'),
            'expected an unprivileged test manager')
    manage(sys.argv[1], sys.argv[2], Path(sys.argv[3]), sys.argv[4])
