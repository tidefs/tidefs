#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Spend an acknowledged reservation after an unrelated file has filled the pool."""

import argparse
from contextlib import ExitStack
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


def run(cli, scratch, step, compare_cli, split, vary, child):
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

    def sync_dir(path):
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    child_mount = mount / 'child'
    child_name = pool + '/child'

    def check_balances(expected, read_only=False):
        if child:
            fs, flags = sp.check_output(['findmnt', '-rn', '-M', child_mount, '-o', 'FSTYPE,OPTIONS'],
                                        timeout=5, text=True).split()
            assert fs == 'fuse' and ('ro' if read_only else 'rw') in flags.split(','), (fs, flags)
            datasets = [pool, child_name]
        else:
            datasets, expected = [pool], [sum(expected)]
        actual = [json.loads(ctl('fs', 'get', ds, 'space.reserved', '--json'))['value'] for ds in datasets]
        assert actual == expected, (datasets, actual, expected)
        if child:
            print('verified parent and child balances:', *actual, flush=True)

    def detach():
        # After SIGKILL, stat on either disconnected FUSE mount can fail.
        targets = sp.check_output(['findmnt', '-rn', '-o', 'TARGET'], text=True, timeout=5).splitlines()
        if str(mount) in targets:
            sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)


    sibling = mount / 'sibling'
    targets = [(mount / 'reserved', b'credit')]
    if split or child:
        targets.append(((child_mount if child else mount) / 'peer', b'peer'))
    grant = GRANT // len(targets)

    def spend():
        nonlocal owner
        start('spend')
        for target, _ in targets:
            info = target.stat()
            assert info.st_size == info.st_blocks * 512 == grant
        prefixes = [0] * len(targets)
        check_balances([grant] * len(targets))

        def close_writer(fd):
            try:
                os.close(fd)
            except OSError as err:
                # FUSE may report the deliberately disconnected owner on close.
                if owner is not None or err.errno != errno.ENOTCONN:
                    raise

        with ExitStack() as stack, mmap.mmap(-1, step * (2 if vary else 1)) as aligned:
            fds = []
            for path, _ in targets:
                fd = os.open(path, os.O_RDWR | os.O_DIRECT)
                stack.callback(close_writer, fd)
                fds.append(fd)
            n = 0
            while prefixes[-1] < grant:
                slot = n % len(targets)
                offset = prefixes[slot]
                length = 2 * step if vary and (n // len(targets)) % 2 else step
                length = min(length, grant - offset)
                _, tag = targets[slot]
                with memoryview(aligned)[:length] as payload:
                    payload[:] = b''.join(contents(tag, i, PAGE)
                                          for i in range(offset // PAGE, (offset + length) // PAGE))
                    try:
                        count = os.pwrite(fds[slot], payload, offset)
                    except OSError as err:
                        if err.errno != errno.ENOSPC:
                            raise
                        break  # Verify every acknowledged prefix before reporting refusal.
                assert count == length, ('short direct write', slot, offset, count, length)
                os.fsync(fds[slot])
                prefixes[slot] += count
                n += 1
            # Close can flush, and a directory sync can publish additional work.
            # Cut while every writer is still open; only the file fsyncs count.
            owner.kill()
            assert owner.wait(timeout=15) == -signal.SIGKILL
            owner = None
        synced = sum(prefixes)
        detach()
        start('recover', read_only=True)
        check_balances([grant - prefix for prefix in prefixes], read_only=True)
        for (target, tag), prefix in zip(targets, prefixes):
            assert target.stat().st_size == grant
            with target.open('rb') as f:
                for offset in range(0, grant, PAGE):
                    want = contents(tag, offset // PAGE, PAGE) if offset < prefix else bytes(PAGE)
                    assert f.read(PAGE) == want, (target.name, offset)
                assert not f.read(1)
        with sibling.open('rb') as f:
            for i in range(64):
                assert f.read(MIB) == contents(b'grow', i, MIB), ('sibling', i)
            assert not f.read(1)
        export()
        if len(targets) > 1:
            print('verified file prefixes:', *prefixes, flush=True)
        print('cold readback verified:', synced, 'bytes synced;', GRANT - synced, 'still reserved', flush=True)
        return synced

    try:
        ctl('pool', 'create', pool, '--file-devices', '--no-mount', '--devices', member)
        start('sibling')
        with sibling.open('xb', buffering=0) as f:
            for i in range(64):
                assert f.write(contents(b'grow', i, MIB)) == MIB
                os.fsync(f.fileno())
        sync_dir(mount)
        export()
        start('grant')
        assert sibling.stat().st_size == 64 * MIB
        if child:
            ctl('fs', 'mk', child_name)
        check_balances([0] * len(targets))
        for target, _ in targets:
            with target.open('xb') as f:
                os.posix_fallocate(f.fileno(), 0, grant)
                os.fsync(f.fileno())
        for path in {target.parent for target, _ in targets}:
            sync_dir(path)
        export()
        if vary:
            print('alternating write sizes:', step, 2 * step, flush=True)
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
        detach()


if not __debug__:
    raise SystemExit('run without -O: verification uses assertions')
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('cli', type=Path)
parser.add_argument('scratch', type=Path)
parser.add_argument('step', type=int, choices=(PAGE, MIB))
parser.add_argument('--compare-cli', type=Path, help='spend the same exported grant with both binaries')
placement = parser.add_mutually_exclusive_group()
placement.add_argument('--child', action='store_true', help='split the grant between the parent filesystem and a mounted child')
placement.add_argument('--split', action='store_true', help='alternate writes to two equal grants in the same filesystem')
parser.add_argument('--vary', action='store_true', help='alternate the write size on each file between step and twice step')
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
scratch = args.scratch.resolve(strict=True)
if not cli.is_file() or not os.access(cli, os.X_OK) or not scratch.is_dir():
    parser.error('expected an executable tidefsctl and an existing private scratch directory')
compare_cli = args.compare_cli.resolve(strict=True) if args.compare_cli else None
if compare_cli is not None and (not compare_cli.is_file() or not os.access(compare_cli, os.X_OK)):
    parser.error('expected an executable comparison tidefsctl')
run(cli, scratch, args.step, compare_cli, args.split, args.vary, args.child)
