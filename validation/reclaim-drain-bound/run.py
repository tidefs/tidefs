# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure fresh reclaim checks and actual drain turns on a disposable FUSE mount."""

import argparse
import errno
import hashlib
import json
import os
import re
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path


MARKER = re.compile(r'^QA_RECLAIM_(INDEX|IDLE|FOREGROUND) (.+)$', re.M)


def summarize(log):
    report = {name: [] for name in ('INDEX', 'IDLE', 'FOREGROUND')}
    for kind, fields in MARKER.findall(log):
        report[kind].append(fields.split())
    indexes = report['INDEX']
    result = {
        'checks': len(indexes),
        'peak_selected_pages': max((int(row[1]) for row in indexes), default=0),
        'peak_index_bytes': max((int(row[2]) for row in indexes), default=0),
        'last_selected_pages': int(indexes[-1][1]) if indexes else None,
        'last_candidate_queue_bytes': int(indexes[-1][3]) if indexes else None,
    }
    for name in ('IDLE', 'FOREGROUND'):
        turns = report[name]
        result[name.lower()] = {
            'turns': len(turns),
            'preparing': sum(row[4] == 'true' for row in turns),
            'rows_retired': sum(int(row[0]) for row in turns),
            'checkpoint_bytes': sum(int(row[2]) for row in turns),
            'last_live_rows': int(turns[-1][3]) if turns else None,
        }
    return result


def run(args, root):
    mount = root / 'mount'
    mount.mkdir()
    member = root / 'member'
    with member.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 256 << 20)
        os.fsync(f.fileno())
    name = 'qareclaim' + secrets.token_hex(5)
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32,
               TIDEFS_CONTENT_CHUNK_SIZE='65536', TIDEFS_QA_RECLAIM_BOUND='1')
    owner = None
    log = root / 'owner.log'

    def ctl(*argv):
        return sp.run([args.cli, 'pool', *argv], env=env, stdin=sp.DEVNULL,
                      capture_output=True, check=True, timeout=30)

    def start(read_only=False):
        nonlocal owner
        with log.open('ab') as out:
            flags = ['--read-only'] if read_only else []
            owner = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                              mount, '--coherency', 'strict', '-o', 'noatime', *flags, '--devices', member],
                             env=env, stdin=sp.DEVNULL, stdout=out, stderr=out)
        deadline = time.monotonic() + 15
        while not mount.is_mount():
            assert owner.poll() is None and time.monotonic() < deadline
            time.sleep(.025)

    def kill_owner():
        nonlocal owner
        owner.kill()
        assert owner.wait(timeout=15) == -9
        owner = None
        sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)

    try:
        ctl('create', name, '--no-mount', '--file-devices', '--devices', member)
        start()
        guard_bytes = b'durable unrelated guard'
        with (mount / 'guard').open('xb', buffering=0) as guard:
            assert guard.write(guard_bytes) == len(guard_bytes)
            os.fsync(guard.fileno())
        path = mount / 'target'
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
        cut = False
        try:
            durations = []
            before = len(log.read_text())
            for i in range(args.count):
                payload = hashlib.shake_256(f'overwrite-{i}'.encode()).digest(128 << 10)
                now = time.monotonic()
                assert os.pwrite(fd, payload, 0) == len(payload)
                os.fsync(fd)
                durations.append(time.monotonic() - now)
                if args.pause and i + 1 < args.count:
                    time.sleep(args.pause)
            after = len(log.read_text())
            print('active', json.dumps(summarize(log.read_text()[before:after])), flush=True)
            time.sleep(args.tail)
            print('quiet', json.dumps(summarize(log.read_text()[after:])), flush=True)
            # Keep the descriptor open through the cut so close cannot rescue a sync.
            kill_owner()
            cut = True
        finally:
            try:
                os.close(fd)
            except OSError as error:
                if not cut or error.errno != errno.ENOTCONN:
                    raise
        for read_only in (True, False):
            start(read_only)
            assert path.read_bytes() == payload
            assert (mount / 'guard').read_bytes() == guard_bytes
            ctl('export', name)
            assert owner.wait(timeout=15) == 0
            owner = None
        print('exact', json.dumps({'writes': args.count, 'pause': args.pause,
                                   'p95_active_ms': round(sorted(durations)[(95 * len(durations) - 1) // 100] * 1000, 3),
                                   'reopens': ['read-only', 'writable']}), flush=True)
    except BaseException:
        if log.exists():
            print(log.read_text()[-8000:], flush=True)
        raise
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        if mount.is_mount():
            sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('scratch', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('count', type=int, choices=range(1, 257), metavar='1..256')
    parser.add_argument('pause', type=float, choices=(0, 0.6))
    parser.add_argument('tail', type=int, choices=(0, 6, 12))
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    with tempfile.TemporaryDirectory(prefix='reclaim-drain-bound.', dir=args.scratch) as root:
        run(args, Path(root))
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
