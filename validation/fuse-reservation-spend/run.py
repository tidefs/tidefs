#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Spend an acknowledged reservation after an unrelated file has filled the pool."""

import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import shutil
import signal
import subprocess as sp
import tempfile
import time

MIB = 1 << 20
PAGE = 4096
GRANT = 16 * MIB


def contents(tag, index, length):
    return hashlib.shake_256(tag + index.to_bytes(4, 'little')).digest(length)


def digest(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(MIB), b''):
            h.update(chunk)
    return h.hexdigest()


def run(cli, scratch, step, compare_cli):
    case = Path(tempfile.mkdtemp(prefix='reservation-spend-', dir=scratch))
    print('fixture:', case, flush=True)
    member = case / 'member.img'
    with member.open('xb') as f:
        f.truncate(96 * MIB)
    mount = case / 'mnt'
    mount.mkdir()
    pool = 'grant' + secrets.token_hex(5)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    owner = None

    def ctl(*args):
        return sp.check_output([cli, *args], env=env, timeout=40, text=True)

    def start(phase, read_only=False):
        nonlocal owner
        assert owner is None and not os.path.ismount(mount)
        opts = ['--read-only'] if read_only else []
        with (case / f'{phase}.log').open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--exit-on-unmount',
                              '--mountpoint', mount, *opts, '--devices', member], env=env,
                             stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and owner.poll() is None:
            if os.path.ismount(mount):
                fs, flags = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'FSTYPE,OPTIONS'],
                                            timeout=5, text=True).split()
                assert fs == 'fuse' and ('ro' if read_only else 'rw') in flags.split(',')
                status = sp.run([cli, 'pool', 'status', pool], env=env, timeout=5,
                                stdout=sp.DEVNULL, stderr=sp.DEVNULL)
                if status.returncode == 0 and mount.stat().st_ino == 1:
                    return
            time.sleep(0.05)
        raise AssertionError(('import did not serve the mount', phase, owner.poll()))

    def export():
        nonlocal owner
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not os.path.ismount(mount)
        owner = None

    def sync_dir():
        fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def reserved():
        return json.loads(ctl('fs', 'get', pool, 'space.reserved', '--json'))['value']

    sibling, target = mount / 'sibling', mount / 'reserved'

    def spend():
        nonlocal owner
        start('spend')
        info = target.stat()
        assert info.st_size == info.st_blocks * 512 == reserved() == GRANT
        synced = 0
        fd = os.open(target, os.O_RDWR | os.O_DIRECT)
        try:
            with mmap.mmap(-1, step) as aligned:
                while synced < GRANT:
                    aligned[:] = b''.join(contents(b'credit', i, PAGE)
                                          for i in range(synced // PAGE, (synced + step) // PAGE))
                    try:
                        count = os.pwrite(fd, aligned, synced)
                    except OSError as err:
                        if err.errno != errno.ENOSPC:
                            raise
                        break  # Verify the acknowledged prefix before reporting refusal.
                    assert count == step, ('short direct write', synced, count, step)
                    os.fsync(fd)
                    synced += count
        finally:
            os.close(fd)
        assert reserved() == GRANT - synced
        sync_dir()
        owner.kill()
        assert owner.wait(timeout=15) == -signal.SIGKILL
        owner = None
        sp.run(['fusermount3', '-u', mount], check=True, timeout=10)
        start('recover', read_only=True)
        assert target.stat().st_size == GRANT and reserved() == GRANT - synced
        with target.open('rb') as f:
            for offset in range(0, GRANT, PAGE):
                want = contents(b'credit', offset // PAGE, PAGE) if offset < synced else bytes(PAGE)
                assert f.read(PAGE) == want, ('target', offset)
            assert not f.read(1)
        with sibling.open('rb') as f:
            for i in range(64):
                assert f.read(MIB) == contents(b'grow', i, MIB), ('sibling', i)
            assert not f.read(1)
        export()
        print('cold readback verified:', synced, 'bytes synced;', GRANT - synced, 'still reserved', flush=True)
        return synced

    try:
        ctl('pool', 'create', pool, '--file-devices', '--no-mount', '--devices', member)
        start('sibling')
        with sibling.open('xb', buffering=0) as f:
            for i in range(64):
                assert f.write(contents(b'grow', i, MIB)) == MIB
                os.fsync(f.fileno())
        sync_dir()
        export()
        start('grant')
        assert sibling.stat().st_size == 64 * MIB and reserved() == 0
        with target.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, GRANT)
            os.fsync(f.fileno())
        sync_dir()
        export()
        if compare_cli is None:
            assert spend() == GRANT, 'ENOSPC while spending an acknowledged reservation'
            print('FUSE-RESERVATION-SPEND-PASS', step, flush=True)
            return

        seed = member
        seed_hash = digest(seed)
        root = case
        results = []
        for label, cli in [('control', cli), ('candidate', compare_cli)]:
            case = root / label
            case.mkdir()
            member = case / 'member.img'
            shutil.copyfile(seed, member)
            assert digest(member) == seed_hash, 'wrong starting member'
            print(f'{label}: {cli}; starting member sha256: {seed_hash}', flush=True)
            results.append(spend())
        assert digest(seed) == seed_hash, 'exported seed changed'
        print(f'matched bytes synced: control={results[0]} candidate={results[1]}', flush=True)
        assert results == [GRANT, GRANT], 'ENOSPC while spending an acknowledged reservation'
        print('FUSE-RESERVATION-SPEND-PASS', step, flush=True)
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        if os.path.ismount(mount):
            sp.run(['fusermount3', '-u', mount], check=True, timeout=10)


if not __debug__:
    raise SystemExit('run without -O: verification uses assertions')
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('cli', type=Path)
parser.add_argument('scratch', type=Path)
parser.add_argument('step', type=int, choices=(PAGE, MIB))
parser.add_argument('--compare-cli', type=Path, help='spend the same exported grant with both binaries')
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
scratch = args.scratch.resolve(strict=True)
if not cli.is_file() or not os.access(cli, os.X_OK) or not scratch.is_dir():
    parser.error('expected an executable tidefsctl and an existing private scratch directory')
compare_cli = args.compare_cli.resolve(strict=True) if args.compare_cli else None
if compare_cli is not None and (not compare_cli.is_file() or not os.access(compare_cli, os.X_OK)):
    parser.error('expected an executable comparison tidefsctl')
run(cli, scratch, args.step, compare_cli)
