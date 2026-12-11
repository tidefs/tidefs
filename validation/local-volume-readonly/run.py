#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check read-only authority on ordinary named ublk attachments."""
import argparse
from contextlib import contextmanager
import errno
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('--expect-write-through', action='store_true', help='expect synced writes through the old package')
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
    pool = 'qavolro' + secrets.token_hex(4)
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
    def attach(name, standalone=False):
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

        cmd = ('block', 'attach', target, *members) if standalone else ('volume', 'attach', target)
        with start(block_log, *cmd, '--queue-depth', '8') as proc:
            disk = ready(proc, block_log, disk_path)
            try:
                yield disk
            finally:
                if standalone:
                    ctl('pool', 'export', pool)
                else:
                    ctl('volume', 'detach', target)
                assert not disk.exists(), disk

    def set_readonly(kind, name, assignment, refusal=None):
        out = ctl(kind, 'set', f'{pool}/{name}', 'access.readonly=' + assignment,
                  '--json', expected=1 if refusal else 0)
        if refusal:
            assert refusal in out.stdout or refusal in out.stderr, out

    def seed(disk, data):
        with disk.open('r+b', buffering=0) as f:
            assert os.pwrite(f.fileno(), data, 0) == page
            os.fsync(f.fileno())

    def check_mode(disk, mode):
        assert sp.check_output(['blockdev', '--getro', disk], timeout=10).strip() == mode

    def check_bytes(disk, data):
        with disk.open('rb', buffering=0) as f:
            assert os.pread(f.fileno(), page, 0) == data

    def check_readonly(disk, data):
        check_mode(disk, b'1')
        assert (Path('/sys/block') / disk.name / 'queue/discard_max_bytes').read_text().strip() == '0'
        check_bytes(disk, data)
        try:
            with disk.open('r+b', buffering=0) as f:
                os.pwrite(f.fileno(), tail, 0)
        except OSError as e:
            assert e.errno in (errno.EROFS, errno.EPERM, errno.EACCES), e
        else:
            raise AssertionError('read-only export allowed pwrite')
        check_bytes(disk, data)

    ctl('filesystem', 'create', f'{pool}/parent', *members)
    for name in ('leaf', 'parent/child', 'parent/override'):
        ctl('volume', 'create', f'{pool}/{name}', '--size', str(8 * mib), *members)
    with imported():
        for name in ('leaf', 'parent/child', 'parent/override'):
            with attach(name) as disk:
                seed(disk, prefix)
        set_readonly('volume', 'leaf', 'on')
        set_readonly('filesystem', 'parent', 'on')
        set_readonly('volume', 'parent/override', 'off')
        for name in ('leaf', 'parent/child'):
            with attach(name) as disk:
                check_bytes(disk, prefix)
                if args.expect_write_through:
                    check_mode(disk, b'0')
                    seed(disk, tail)
                    check_bytes(disk, tail)
                    print('REPRODUCED-READONLY-WRITE-THROUGH mounted', name, flush=True)
                else:
                    check_readonly(disk, prefix)
                    set_readonly('volume', name, 'off', 'actively exported')
                    if name == 'parent/child':
                        set_readonly('filesystem', 'parent', 'off', 'actively exported')
                        p = ctl('filesystem', 'rename', f'{pool}/parent',
                                f'{pool}/moved', expected=1)
                        assert 'actively exported' in p.stderr, p
                    check_readonly(disk, prefix)
                    print('READONLY-AUTHORITY-PASS mounted', name, flush=True)
        with attach('parent/override') as disk:
            if not args.expect_write_through:
                set_readonly('volume', 'parent/override', 'on', 'actively exported')
            seed(disk, tail)
            check_bytes(disk, tail)

    def member_digest():
        with member.open('rb') as image:
            return hashlib.file_digest(image, 'sha256').digest()

    for name in ('leaf', 'parent/child'):
        before = member_digest()
        with attach(name, standalone=True) as disk:
            if args.expect_write_through:
                check_bytes(disk, tail)
                check_mode(disk, b'0')
                seed(disk, prefix)
                print('REPRODUCED-READONLY-WRITE-THROUGH standalone', name, flush=True)
            else:
                check_readonly(disk, prefix)
                set_readonly('volume', name, 'off', 'unsupported live-owner command')
                if name == 'parent/child':
                    set_readonly('filesystem', 'parent', 'off', 'unsupported live-owner command')
                # A before/after-only check misses labels activated for the
                # life of the attachment and restored by clean export.
                assert member_digest() == before, 'read-only attach changed the member'
                with attach('parent/override') as sibling:
                    check_readonly(sibling, tail)
                refused = ctl('volume', 'resize', f'{pool}/parent/override',
                              '--size', str(16 * mib), expected=1)
                assert 'read-only' in refused.stderr, refused
                assert member_digest() == before, 'read-only owner changed the member'
                print('READONLY-AUTHORITY-PASS standalone', name, flush=True)
        if not args.expect_write_through:
            assert member_digest() == before, 'read-only detach changed the member'

    if not args.expect_write_through:
        with imported():
            set_readonly('volume', 'leaf', 'off')
            with attach('leaf') as disk:
                check_mode(disk, b'0')
                seed(disk, tail)
                check_bytes(disk, tail)
        with attach('leaf', standalone=True) as disk:
            check_bytes(disk, tail)


with tempfile.TemporaryDirectory(prefix='tidefs-volume-readonly-') as scratch:
    history(Path(scratch))
