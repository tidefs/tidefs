#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise clean and failed export of a real two-member FUSE Pool."""

import argparse
import hashlib
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('scratch', type=Path)
parser.add_argument('--fail-barrier', action='store_true')
args = parser.parse_args()
ctl = args.binary.resolve(strict=True)
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
with tempfile.TemporaryDirectory(prefix='tidefs-close-runtime.', dir=args.scratch) as rt:
    # Even if the fixture aborts, do not expose QA endpoints to other users.
    work = Path(tempfile.mkdtemp(prefix='tidefs-close.', dir=args.scratch)).resolve()
    print(f'fixture: {work}', flush=True)
    sp.run(['mount', '--bind', rt, '/run/tidefs'], check=True, timeout=10)
    owner = None
    members = []
    mountpoint = work / 'mount'
    mountpoint.mkdir()
    name = 'close' + work.name.rsplit('.', 1)[-1]
    source = 'tidefs-' + name
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    marker = work / 'injected'
    preload = {}

    def cli(*command, check=True):
        return sp.run([ctl, *command], env=env, text=True, capture_output=True,
                      check=check, timeout=90)

    def mounted():
        entry = sp.run(['findmnt', '-rn', '-M', mountpoint, '-o', 'SOURCE,FSTYPE'],
                       text=True, capture_output=True, timeout=5).stdout.strip()
        assert not entry or entry == f'{source} fuse', entry
        return bool(entry)

    def start(phase, read_only=False, extra=None):
        global owner
        command = ['pool', 'import', name, '--foreground', '--exit-on-unmount',
                   '--mountpoint', mountpoint, '--devices', *(loop for _, loop in members),
                   '--fs-name', source, '--coherency', 'writeback', '--writeback-cache',
                   '--options', 'noatime,dev,allow_other']
        if read_only:
            command.append('--read-only')
        log = work / f'{phase}.log'
        with log.open('x') as out:
            owner = sp.Popen([ctl, *command], env=env | (extra or {}), stdin=sp.DEVNULL,
                             stdout=out, stderr=sp.STDOUT)
        until = time.monotonic() + 40
        while time.monotonic() < until and owner.poll() is None:
            if mounted() and cli('pool', 'status', name, check=False).returncode == 0:
                return
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def export(phase, fail=False):
        global owner
        loops = [path for _, path in members]
        began = time.monotonic_ns()
        result = cli('pool', 'export', name, '--devices', *loops, check=False)
        replied = time.monotonic_ns()
        status = owner.wait(timeout=25)
        stopped = time.monotonic_ns()
        assert not mounted()
        owner = None
        state = cli('pool', 'status', name, '--devices', *loops, check=False)
        if fail:
            print(result.stderr, end='')
            assert result.returncode != 0 and status != 0 and marker.exists()
            assert 'close mounted Pool/filesystem owner before label export' in result.stderr
            assert state.returncode != 0 and 'device labels report ACTIVE state' in state.stderr
            print('member EIO refused export, labels remained ACTIVE')
        else:
            assert result.returncode == status == state.returncode == 0, (result, state, status)
            assert 'EXPORTED' in state.stdout, state
            print(f'{phase} reply_ns {replied - began} exit_ns {stopped - began}')

    try:
        for i in range(2):
            image = work / f'member-{i}'
            with image.open('xb') as f:
                os.posix_fallocate(f.fileno(), 0, 1 << 30)
            loop = sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=15).strip()
            members.append((image, loop))
        sp.run(['udevadm', 'settle', '--timeout=10'], check=True, timeout=12)
        cli('pool', 'create', name, '--no-mount', '--redundancy', 'replicated=2', '--devices',
            *(loop for _, loop in members))
        if args.fail_barrier:
            symbols = (row.split() for row in sp.check_output(['nm', '-S', '-n', ctl], text=True,
                                                               timeout=10).splitlines())
            (symbol,) = [row for row in symbols if len(row) == 4 and row[2] in ('T', 't')
                         and 'PoolDatasetOwner25close_selected_filesystem17h' in row[3]]
            library = work / 'close-sync.so'
            sp.run(['cc', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared', '-o', library,
                    Path(__file__).with_name('close-sync.c'), '-ldl'], check=True, timeout=30)
            preload = dict(LD_PRELOAD=str(library), TIDEFS_TEST_MEMBER=members[0][1],
                           TIDEFS_TEST_CLOSE_SYMBOL=':'.join(symbol[:2]),
                           TIDEFS_TEST_CLOSE_MARKER=str(marker))
        start('writable', extra=preload)
        directory = os.open(mountpoint, os.O_RDONLY | os.O_DIRECTORY)
        try:
            began = time.monotonic_ns()
            for i in range(24):
                data = hashlib.shake_256(f's6 mirror exit {i}'.encode()).digest(1 << 20)
                with (mountpoint / 'src').open('wb') as f:
                    assert f.write(data) == len(data)
                    f.flush()
                    os.fsync(f.fileno())
                with (mountpoint / 'src').open('rb') as src, (mountpoint / 'new').open('xb') as dst:
                    assert os.copy_file_range(src.fileno(), dst.fileno(), len(data)) == len(data)
                    os.fsync(dst.fileno())
                os.replace(mountpoint / 'new', mountpoint / 'final')
                os.fsync(directory)
            print(f'workload_ns {time.monotonic_ns() - began}')
        finally:
            os.close(directory)
        exact = {path: (path.stat().st_ino, path.read_bytes())
                 for path in (mountpoint / 'final', mountpoint / 'src')}
        assert all(image == data for _, image in exact.values())
        export('writable', args.fail_barrier)
        start('reopen', read_only=not args.fail_barrier)
        assert not (mountpoint / 'new').exists()
        for path, (inode, image) in exact.items():
            assert path.stat().st_ino == inode and path.read_bytes() == image
        export('reopen')
        print('MIRRORED-FUSE-EXPORT-PASS')
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=12)
        if mounted():
            sp.run(['umount', '--', mountpoint], check=True, timeout=20)
        for image, loop in members:
            mapped = sp.check_output(['losetup', '-j', image], text=True, timeout=5)
            assert mapped.startswith(loop + ':'), mapped
            sp.run(['losetup', '--detach', loop], check=True, timeout=18)
            assert not sp.check_output(['losetup', '-j', image], text=True, timeout=5)
            image.unlink()
        sp.run(['umount', '--', '/run/tidefs'], check=True, timeout=20)
