#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import ctypes
import errno
import hashlib
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

MIB = 1 << 20
PAGE = 4096
KEEP_SIZE = 0x01
ZERO_RANGE = 0x10


def run(cli, scratch, allocation):
    row = Path(tempfile.mkdtemp(prefix='fuse-zero-range-growth-', dir=scratch))
    print(f'fixture: {row}', flush=True)
    member = row / 'member'
    with member.open('xb') as f:
        f.truncate(64 * MIB)
    mount = row / 'mnt'
    mount.mkdir()
    name = 'zerogrowth' + secrets.token_hex(4)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='53' * 32)
    owner = None
    fallocate = ctypes.CDLL(None, use_errno=True).fallocate
    fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_longlong, ctypes.c_longlong]

    def ctl(*args):
        return sp.check_output([cli, *args], env=env, text=True, timeout=30)

    def start(phase, fault_env=None):
        nonlocal owner
        with (row / f'{phase}.log').open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                              '--mountpoint', mount, '--devices', member], env=env | (fault_env or {}),
                             stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 20
        while time.monotonic() < until and owner.poll() is None:
            if os.path.ismount(mount):
                assert sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'FSTYPE'],
                                       text=True, timeout=5).strip() == 'fuse'
                return
            time.sleep(.025)
        raise AssertionError(f'FUSE did not start: {phase}')

    def stop():
        nonlocal owner
        ctl('pool', 'export', name)
        assert owner.wait(timeout=15) == 0 and not os.path.ismount(mount)
        owner = None

    def sync_dir():
        fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def allocate_fault():
        witness = b'tidefs:allocate:short-tail-rewrite-witness'
        accepted = witness + hashlib.shake_256(b'committed allocated file').digest(PAGE - len(witness))
        sibling_data = hashlib.shake_256(b'earlier accepted sibling').digest(PAGE)
        so, arm, hit = (row / key for key in ('fail-tail.so', 'arm', 'hit'))
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', '-o',
                so, Path(__file__).with_name('fail-tail.c'), '-ldl'], check=True, timeout=30)
        target = mount / 'target'
        sibling = mount / 'sibling'
        start('initial')
        with target.open('xb', buffering=0) as f:
            assert f.write(accepted) == len(accepted)
            os.fsync(f.fileno())
        sync_dir()
        stop()
        start('fault', {'LD_PRELOAD': str(so), 'TIDEFS_TEST_ALLOCATE_ARM': str(arm),
                        'TIDEFS_TEST_ALLOCATE_HIT': str(hit)})

        def state(path):
            info = path.stat()
            return info.st_size, info.st_blocks

        prior = state(target)
        with target.open('r+b', buffering=0) as f, sibling.open('xb', buffering=0) as g:
            assert g.write(sibling_data) == len(sibling_data)
            arm.touch()
            try:
                assert fallocate(f.fileno(), 0, MIB, 4 * MIB) == -1
                assert ctypes.get_errno() == errno.EIO and hit.exists(), ctypes.get_errno()
            finally:
                arm.unlink()
            assert state(target) == prior and target.read_bytes() == accepted
            assert sibling.read_bytes() == sibling_data
            os.fsync(g.fileno())
            os.fsync(f.fileno())
        sync_dir()
        stop()
        start('reopen-after-eio')
        assert state(target) == prior, ('refused allocation changed reopened EOF or blocks', prior, state(target))
        assert target.read_bytes() == accepted and sibling.read_bytes() == sibling_data
        stop()
        print('EIO preserved allocation, EOF, exact bytes and sibling after export and reopen', flush=True)
        start('retry')
        with target.open('r+b', buffering=0) as f:
            assert fallocate(f.fileno(), 0, MIB, 4 * MIB) == 0, ctypes.get_errno()
            assert state(target) == (5 * MIB, prior[1] + 4 * MIB // 512)
            assert fallocate(f.fileno(), KEEP_SIZE, 6 * MIB, MIB) == 0, ctypes.get_errno()
            os.fsync(f.fileno())
        stop()
        start('reopen-after-retry')
        assert state(target) == (5 * MIB, prior[1] + 5 * MIB // 512)
        assert target.read_bytes() == accepted.ljust(5 * MIB, b'\x00')
        assert sibling.read_bytes() == sibling_data
        stop()
        print('funded allocation and KEEP_SIZE both survived reopen with exact block charge', flush=True)

    data = hashlib.shake_256(b'committed short tail').digest(3 * PAGE)
    pending = hashlib.shake_256(b'pending sibling bytes').digest(PAGE)
    expected = {}
    expected_blocks = {}
    try:
        ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
        if allocation:
            allocate_fault()
            return
        start('initial')
        cases = ('refused-cross', 'refused-gap', 'funded-cross', 'funded-gap')
        for prefix in ('', 'keep-'):
            for label in cases:
                with (mount / (prefix + label)).open('xb', buffering=0) as f:
                    assert f.write(data) == len(data)
                    os.fsync(f.fileno())
        sync_dir()
        for prefix, mode in (('', ZERO_RANGE), ('keep-', ZERO_RANGE | KEEP_SIZE)):
            for case, offset in (('refused-cross', PAGE), ('refused-gap', 4 * MIB)):
                label = prefix + case
                path = mount / label
                with (mount / 'sibling').open('w+b', buffering=0) as sibling, path.open('r+b', buffering=0) as f:
                    sibling.write(pending)
                    before = os.fstat(f.fileno())
                    ctypes.set_errno(0)
                    result = fallocate(f.fileno(), mode, offset, 128 * MIB)
                    assert result == -1 and ctypes.get_errno() == errno.ENOSPC, (label, result, ctypes.get_errno())
                    after = os.fstat(f.fileno())
                    print(f'{label}: ENOSPC, EOF {before.st_size} -> {after.st_size}', flush=True)
                    assert (after.st_size, after.st_blocks) == (before.st_size, before.st_blocks)
                    assert path.stat().st_size == len(data) and f.read() == data
                    sibling.seek(0)
                    assert sibling.read() == pending
                    os.fsync(sibling.fileno())
                    os.fsync(f.fileno())
                expected[label] = data
                expected_blocks[label] = before.st_blocks
            for case, offset, length in (('funded-cross', PAGE, 8 * PAGE),
                                         ('funded-gap', 4 * MIB, PAGE)):
                label = prefix + case
                path = mount / label
                with path.open('r+b', buffering=0) as f:
                    before = os.fstat(f.fileno())
                    assert fallocate(f.fileno(), mode, offset, length) == 0, (label, ctypes.get_errno())
                    after = os.fstat(f.fileno())
                    eof = len(data) if mode & KEEP_SIZE else offset + length
                    assert after.st_size == eof, (label, after.st_size, eof)
                    new_charge = offset + length - max(len(data), offset)
                    assert (after.st_blocks - before.st_blocks) * 512 == new_charge, (label, after.st_blocks)
                    assert fallocate(f.fileno(), mode, offset, length) == 0, (label, ctypes.get_errno())
                    assert os.fstat(f.fileno()).st_blocks == after.st_blocks
                    expected_blocks[label] = after.st_blocks
                    os.fsync(f.fileno())
                    expected[label] = data[:offset].ljust(eof, b'\x00')
                    assert f.read() == expected[label], label
        expected['sibling'] = pending
        expected_blocks['sibling'] = PAGE // 512
        sync_dir()
        stop()
        start('reopen')
        for label, payload in expected.items():
            path = mount / label
            actual = path.stat()
            assert actual.st_size == len(payload), (label, 'reopened EOF', actual.st_size, len(payload))
            assert actual.st_blocks == expected_blocks[label], (label, 'reopened block count', actual.st_blocks)
            assert path.read_bytes() == payload, label
        with (mount / 'funded-gap').open('rb') as gap:
            hole = os.lseek(gap.fileno(), 0, os.SEEK_HOLE)
            assert len(data) <= hole < MIB, hole
            assert os.lseek(gap.fileno(), MIB, os.SEEK_HOLE) == MIB
        stop()
        print('extending and KEEP_SIZE refusals, funded ranges, and sibling reopened exactly', flush=True)
    finally:
        if os.path.ismount(mount):
            sp.run(['umount', mount], timeout=10, check=True)
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Check FUSE ZERO_RANGE growth and capacity refusal')
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--allocate-eio', action='store_true',
                        help='check ordinary allocation with an injected member read error')
    args = parser.parse_args()
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.allocate_eio)
