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
    selection = dict(devices=[str(member)], pool=list(UUID(label['pool_guid']).bytes), pool_name=pool,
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


def volume_grant(cli, member, selection, attempt, closed):
    # First recover and check the raw test disk read-only. Only then may
    # the guest reformat this same volume and recover it read-only again.
    if attempt == 3:
        command(cli, member, b'', 'volume', 'set', 'cardblk/disk', 'access.readonly=off')
    if attempt in (2, 3):
        size = 136 if attempt == 2 else 2048
        resized = command(cli, member, b'', 'volume', 'resize', 'cardblk/disk', '--size', f'{size}KiB')
        require(resized['size'] == size * 1024, 'wrong offline volume size')
        # Resize reports the volume generation. The attachment pins a Pool
        # generation, which also advances on independent property changes.
        selection['minimum_generation'] = closed + 1
    if attempt in (2, 4):
        command(cli, member, b'', 'volume', 'set', 'cardblk/disk', 'access.readonly=on')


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
        for attempt in range(1, 4 if files else 5):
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
            if not files and attempt > 1:
                volume_grant(cli, member, selection, attempt, closed)
            read_only = attempt > 1 if files else attempt in (2, 4)
            if read_only:
                before = member_state(member)
            if not files:
                if read_only:
                    refused(peer, history, selection, root, b'wrong volume access mode')
                selection['export']['Volume']['read_only'] = read_only
            with manager(peer, history, selection, root, board) as (child, report, errors):
                if child.wait() != 0:
                    errors.seek(0)
                    sys.stderr.buffer.write(errors.read())
                    raise SystemExit('manager failed')
                session, opened, closed, *ops = REPORT.unpack(receive(report, REPORT.size))
                require(not report.recv(1) and session == last + attempt and closed >= opened,
                        'wrong manager handback')
                writes = ops[0 if files else 1]
                if not files and attempt == 1:
                    require(ops[0] and writes == 4 and ops[2], 'wrong raw read/write/flush counts')
                if not files and attempt == 3:
                    require(all(ops[:3]) and closed > opened, 'missing disk filesystem publication')
                if not files and attempt == 4:
                    require(ops[0], 'no disk filesystem reads on replacement')
                counts = [a + b for a, b in zip(counts, ops)]
                if read_only:
                    require(not writes and opened == closed and before == member_state(member),
                            'read-only service changed the Pool')
                    print(f'PASSED {kind} session {session} read-only member unchanged', file=sys.stderr)
            print(f'{kind} manager {child.pid}: session {session} generation {opened} -> {closed}, '
                  f'writes {writes}', file=sys.stderr)
    if files:
        require(counts[0] == 2 and all(counts), 'wrong write/barrier/forget counts')
    print(f'PASSED Linux named Pool {kind} reopen, dispatches {counts}', file=sys.stderr)


if __name__ == '__main__':
    require(os.geteuid() != 0 and len(sys.argv) == 5 and sys.argv[4] in ('block', 'file'),
            'expected an unprivileged test manager')
    manage(sys.argv[1], sys.argv[2], Path(sys.argv[3]), sys.argv[4])
