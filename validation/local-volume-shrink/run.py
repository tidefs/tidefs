#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check that an offline named-volume shrink refuses to remove mapped blocks."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import secrets
import struct
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('--expect-truncation', action='store_true', help='negative control on the old package')
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
page = 4096
mib = 1 << 20
prefix = b'P' * page
tail = b'T' * page


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p


@contextmanager
def start(log, *args):
    with log.open('wb') as out:
        proc = sp.Popen([cli, *args], env=env, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
    try:
        yield proc
        assert proc.wait(timeout=20) == 0, log.read_text()
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=12)
            except sp.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=8)


def ready(proc, log, check):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        assert proc.poll() is None, log.read_text()
        found = check()
        if found:
            return found
        time.sleep(.025)
    raise AssertionError(log.read_text())


def history(root):
    pool = 'qashrink' + secrets.token_hex(4)
    member = root / 'member'
    with member.open('xb') as f:
        f.truncate(128 * mib)
    members = ('--devices', member)
    mount = root / 'mnt'
    mount.mkdir()
    log = root / 'owner.log'
    block_log = root / 'attach.log'
    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *members)

    @contextmanager
    def imported():
        try:
            with start(log, 'pool', 'import', pool, '--foreground', '--mountpoint', mount,
                       *members) as proc:
                ready(proc, log, lambda: os.path.ismount(mount))
                yield
                ctl('pool', 'export', pool)
        finally:
            if os.path.ismount(mount):
                sp.run(['umount', mount], check=True, timeout=10)

    @contextmanager
    def attach(name):
        target = f'{pool}/{name}'

        def disk_path():
            p = sp.run([cli, 'pool', 'status', pool, '--json'], env=env, text=True,
                       capture_output=True, timeout=8)
            if p.returncode == 0:
                for row in json.loads(p.stdout).get('block_attachments', []):
                    if row['volume'] == name and row.get('device'):
                        disk = Path(row['device'])
                        if disk.is_block_device():
                            return disk
            return None

        with start(block_log, 'volume', 'attach', target, '--queue-depth', '8') as proc:
            disk = ready(proc, block_log, disk_path)
            yield disk
            ctl('volume', 'detach', target)
            assert not disk.exists(), disk

    def resize(name, size, expected=0):
        proc = ctl('volume', 'resize', f'{pool}/{name}', '--json', '--size', str(size), *members,
                   expected=expected)
        report = json.loads(proc.stdout)
        if expected == 0:
            assert report['ok'] and report['size'] == size, report
        else:
            assert not report['ok'] and 'mapped tail' in report['error'], report

    def member_digest():
        with member.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').digest()

    def verify(disk, size, offset, expected):
        assert int(sp.check_output(['blockdev', '--getsize64', disk], timeout=10)) == size
        with disk.open('rb', buffering=0) as f:
            assert os.pread(f.fileno(), page, 0) == prefix
            assert os.pread(f.fileno(), page, offset) == expected

    # Exercise both a partial chunk and removal of a high radix subtree.
    for name, old, new, offset in (
        ('partial', 8 * mib, mib + page, mib + 2 * page),
        ('radix', 260 * mib, 256 * mib - page, 256 * mib + page),
    ):
        ctl('volume', 'create', f'{pool}/{name}', '--size', str(old), *members)
        with imported(), attach(name) as disk:
            with disk.open('r+b', buffering=0) as f:
                assert os.pwrite(f.fileno(), prefix, 0) == page
                assert os.pwrite(f.fileno(), tail, offset) == page
                os.fsync(f.fileno())
            verify(disk, old, offset, tail)
        before = member_digest()
        if args.expect_truncation:
            resize(name, new)
            resize(name, old)
            with imported(), attach(name) as disk:
                verify(disk, old, offset, bytes(page))
            print('REPRODUCED-MAPPED-TAIL-LOSS', name, flush=True)
            continue
        resize(name, new, expected=1)
        assert member_digest() == before, name
        with imported(), attach(name) as disk:
            verify(disk, old, offset, tail)
            queue = Path('/sys/class/block') / disk.name / 'queue/write_zeroes_max_bytes'
            assert int(queue.read_text()) >= 2 * page
            with disk.open('r+b', buffering=0) as f:
                fcntl.ioctl(f.fileno(), 0x127f, struct.pack('=QQ', offset, 2 * page))  # BLKZEROOUT
                os.fdatasync(f.fileno())
            verify(disk, old, offset, bytes(page))
        # The zeroed mapping still prevents removal. The next block is a hole.
        resize(name, offset + page)
        before = member_digest()
        resize(name, new, expected=1)
        assert member_digest() == before, name
        with imported(), attach(name) as disk:
            verify(disk, offset + page, offset, bytes(page))
            sp.run(['blkdiscard', '--offset', str(offset), '--length', str(page), disk],
                   check=True, timeout=10)
            with disk.open('r+b', buffering=0) as f:
                os.fsync(f.fileno())
            verify(disk, offset + page, offset, bytes(page))
        resize(name, new)
        with imported(), attach(name) as disk:
            verify(disk, new, offset, b'')
        resize(name, old)
        with imported(), attach(name) as disk:
            verify(disk, old, offset, bytes(page))
        print('PROTECTED-TAIL-PASS', name, flush=True)


with tempfile.TemporaryDirectory(prefix='tidefs-volume-shrink-') as scratch:
    history(Path(scratch))
