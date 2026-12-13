#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the experimental close contract on a disposable Linux FUSE mount."""

import argparse
import errno
import hashlib
import mmap
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

MARKER = b's8-raw-member-fail-this-one-append-only'
DATA = MARKER + hashlib.shake_256(b'new').digest(4096 - len(MARKER))
GUARD = hashlib.shake_256(b'committed').digest(4096)
PEER = hashlib.shake_256(b'peer').digest(4096)
DIRTY_PERMITS = 2048  # Pinned LocalAdmissionConfig::default, not a byte limit.


def fill_dirty_permits(paths, member, log, mode):
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        for path, data in list(paths.items())[:-1]:
            path.write_bytes(data)
        assert media.find(MARKER) == -1, 'dirty permit fill already materialized the first file'
        assert 'S8_INJECTED_' not in log.read_text()
        print(f'{DIRTY_PERMITS} linked files closed without materializing first file', flush=True)
        successor, data = list(paths.items())[-1]
        if mode == 'pressure-before':
            return
        fd = os.open(successor, os.O_WRONLY)
        if mode == 'pressure-error':
            # Keep the descriptor open through owner loss. RELEASE is
            # not the operation responsible for the predecessor drain.
            expect_eio(lambda: os.write(fd, data))
            assert log.read_text().count('S8_INJECTED_MEMBER_BARRIER') == 1
            expect_eio(lambda: os.fsync(fd))
            print('successor WRITE hit the prior group barrier and was refused', flush=True)
            return fd
        try:
            assert os.write(fd, data) == len(data)
            assert media.find(MARKER) >= 0, 'successor WRITE did not drain the earlier group'
            assert os.fstat(fd).st_size == len(data)
        finally:
            os.close(fd)
        print('successor WRITE drained the full prior group and accepted new bytes', flush=True)



def sync(path, *, directory=False):
    fd = os.open(path, os.O_RDONLY | (os.O_DIRECTORY if directory else 0))
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def expect_eio(action):
    try:
        action()
    except OSError as error:
        assert error.errno == errno.EIO, error
    else:
        raise AssertionError('operation did not report its member failure')


def run(args, mode):
    name = 'qaclose' + secrets.token_hex(5)
    with tempfile.TemporaryDirectory(prefix=name + '-', dir=args.scratch) as root:
        base = Path(root)
        point = base / 'mount'
        point.mkdir()
        member = base / 'member'
        with member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 256 << 20)
            os.fsync(f.fileno())
        env = {key: value for key, value in os.environ.items()
               if not key.startswith('TIDEFS_') and key != 'LD_PRELOAD'}
        env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '43' * 32
        guard, target, peer = (point / f for f in ('guard', 'target', 'peer'))
        cross_file_sync = mode.startswith('peer-')
        pressure = mode.startswith('pressure-')
        paths = {point / f'credit-{i:04}': DATA if i == 0 else
                 hashlib.shake_256(f'credit-{i}'.encode()).digest(4096)
                 for i in range(DIRTY_PERMITS + 1)} if pressure else {}
        owner = None
        live = []

        def cli(*argv, check=True):
            return sp.run([args.cli, *argv], env=env, check=check,
                          stdin=sp.DEVNULL, capture_output=True, timeout=30)

        def ctl(*argv, check=True):
            return cli('pool', *argv, check=check)

        def verify_snapshot(present):
            captured = cli('snapshot', 'extract', name + '@retained', '/target', check=False)
            if present:
                assert captured.returncode == 0 and captured.stdout == DATA, captured
                assert cli('snapshot', 'extract', name + '@retained', '/guard').stdout == GUARD
            else:
                assert captured.returncode != 0 and not captured.stdout, captured
                assert b'not found' in captured.stderr.lower(), captured

        def mount(phase, *, retain=False, fault=False, readonly=False):
            nonlocal owner
            flags = ['--read-only'] if readonly else []
            options = env.copy()
            if retain:
                options['TIDEFS_QA_RETAIN_DIRTY_CLOSE'] = '1'
            if fault:
                options.update(LD_PRELOAD=str(args.fault), S8_FAULT_STAGE='barrier', S8_FAULT_MEMBER=str(member))
            with (base / (phase + '.log')).open('xb') as log:
                owner = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                                  point, '-o', 'noatime', *flags, '--devices', member], env=options,
                                 stdout=log, stderr=log, stdin=sp.DEVNULL)
            until = time.monotonic() + 15
            while not point.is_mount():
                assert owner.poll() is None and time.monotonic() < until
                time.sleep(.025)
            ctl('status', name)

        def export(*, fail=False, preserve_active=False):
            nonlocal owner
            result = ctl('export', name, '--devices', member, check=False)
            status = owner.wait(timeout=20)
            owner = None
            assert not point.is_mount()
            state = ctl('status', name, '--devices', member, check=False)
            if fail:
                assert result.returncode != 0 and status != 0, (result, status)
                assert b'close mounted Pool/filesystem owner before label export' in result.stderr, result
            else:
                assert result.returncode == status == 0, (result, status)
            if fail or preserve_active:
                assert state.returncode != 0 and b'device labels report ACTIVE state' in state.stderr, state
            else:
                assert state.returncode == 0 and b'EXPORTED' in state.stdout, state

        def cut():
            nonlocal owner
            owner.kill()
            assert owner.wait(timeout=15) == -9
            owner = None
            sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)

        def verify(expected):
            files = {guard: GUARD, target: expected}
            if cross_file_sync:
                files[peer] = PEER if mode == 'peer-sync' else b''
            for i, (path, data) in enumerate(paths.items()):
                selected = mode == 'pressure-export' or (mode == 'pressure-drain' and i < DIRTY_PERMITS)
                files[path] = data if selected else b''
            for _ in range(2):
                assert set(point.iterdir()) == set(files)
                for path, data in files.items():
                    assert path.read_bytes() == data, path

        try:
            ctl('create', name, '--file-devices', '--no-mount', '--devices', member)
            mount('seed')
            guard.write_bytes(GUARD)
            target.touch(exist_ok=False)
            for path in paths:
                path.touch(exist_ok=False)
            if cross_file_sync:
                peer.touch(exist_ok=False)
                sync(peer)
            sync(guard)
            sync(target)
            sync(point, directory=True)
            export()
            mount('live', retain=mode != 'stock-error', fault=mode.endswith('error'))
            if pressure:
                descriptor = fill_dirty_permits(paths, member, base / 'live.log', mode)
                if descriptor is not None:
                    live.append(descriptor)
            else:
                fd = os.open(target, os.O_WRONLY)
                assert os.write(fd, DATA) == len(DATA)
                if mode == 'stock-error':
                    expect_eio(lambda: os.close(fd))
                else:
                    os.close(fd)
                    assert 'S8_INJECTED_' not in (base / 'live.log').read_text(), 'fault before close completed'
                    if cross_file_sync:
                        declared_clean = os.open(guard, os.O_RDONLY)
                        live.append(declared_clean)
                        rd = os.open(target, os.O_RDONLY)
                        live.append(rd)
                        assert os.pread(rd, len(DATA), 0) == DATA
                        os.fsync(declared_clean)
                        assert 'S8_INJECTED_' not in (base / 'live.log').read_text(), 'clean guard sync ran target barrier'
                        peer_fd = os.open(peer, os.O_RDWR)
                        live.append(peer_fd)
                        assert os.write(peer_fd, PEER) == len(PEER)
                        assert 'S8_INJECTED_' not in (base / 'live.log').read_text(), 'peer write ran target barrier'
                        if mode == 'peer-sync-error':
                            expect_eio(lambda: os.fsync(peer_fd))
                            assert (base / 'live.log').read_text().count('S8_INJECTED_MEMBER_BARRIER') == 1
                            expect_eio(lambda: os.fsync(rd))
                            expect_eio(lambda: os.fsync(peer_fd))
                            print('clean guard sync succeeded; dirty peer sync hit target barrier and fenced both files', flush=True)
                        else:
                            os.fsync(peer_fd)
                            print('dirty peer sync completed; checking which files reached the selected root', flush=True)
                    elif mode.startswith('snapshot'):
                        # Reopen no handle to the target before the admin trigger.
                        verify_snapshot(False)
                        with member.open('rb') as raw, mmap.mmap(raw.fileno(), 0, access=mmap.ACCESS_READ) as media:
                            assert media.find(MARKER) == -1, 'target reached member before snapshot creation'
                        assert 'S8_INJECTED_' not in (base / 'live.log').read_text()
                        result = cli('snapshot', 'create', name + '@retained', check=False)
                        if mode == 'snapshot-error':
                            assert result.returncode != 0 and b'failed to create' in result.stderr, result
                            assert b'sync prepublication batch' in result.stderr, result
                            assert (base / 'live.log').read_text().count('S8_INJECTED_MEMBER_BARRIER') == 1
                            retry = cli('snapshot', 'create', name + '@retained', check=False)
                            assert retry.returncode != 0 and not retry.stdout, retry
                            assert b'refusing to fall back to direct device access' in retry.stderr, retry
                            rd = os.open(target, os.O_RDONLY)
                            live.append(rd)
                            expect_eio(lambda: os.fsync(rd))
                        else:
                            assert result.returncode == 0 and b'created' in result.stdout, result
                    elif not mode.startswith('export'):
                        # Keep the new read handle open. Its close would otherwise use
                        # the ordinary path and could materialize this dirty inode.
                        rd = os.open(target, os.O_RDONLY)
                        live.append(rd)
                        assert 'S8_INJECTED_' not in (base / 'live.log').read_text(), 'fault while opening reader'
                        if mode != 'sync-error':
                            assert os.pread(rd, len(DATA), 0) == DATA
                        if mode == 'after-sync':
                            os.fsync(rd)
                            sync(point, directory=True)
                        elif mode == 'sync-error':
                            expect_eio(lambda: os.fsync(rd))
                            expect_eio(lambda: os.fsync(rd))
                            expect_eio(lambda: sync(point, directory=True))
            if mode.startswith('export') or mode == 'pressure-export':
                assert not live
                export(fail=mode == 'export-error')
            else:
                cut()
            log = (base / 'live.log').read_text()
            errors = log.count('S8_INJECTED_MEMBER_BARRIER')
            assert errors == int(mode.endswith('error'))
            if mode == 'export-error':
                assert 'FUSE filesystem teardown: Input/output error' in log
                assert 'Pool label export withheld' in log
            mount('reopen', readonly=True)
            expected = DATA if mode in ('after-sync', 'export', 'peer-sync', 'snapshot') else b''
            verify(expected)
            if mode.startswith('snapshot'):
                verify_snapshot(mode == 'snapshot')
            if mode == 'export-error':
                export(preserve_active=True)
            elif mode in ('export', 'pressure-export'):
                export()
            else:
                ctl('export', name)
                assert owner.wait(timeout=15) == 0
                owner = None
            if mode == 'export-error':
                mount('repair')
                verify(expected)
                export()
                print('failed export left ACTIVE labels; writable recovery exported exact prior bytes', flush=True)
            print('PASS', mode, 'barrier faults', errors, flush=True)
        except BaseException:
            for log in sorted(base.glob('*.log')):
                print(log.name, log.read_text()[-4000:], flush=True)
            raise
        finally:
            if owner is not None and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=10)
            for fd in live:
                try:
                    os.close(fd)
                except OSError as error:
                    if error.errno not in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO):
                        raise
            if point.is_mount():
                sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)


parser = argparse.ArgumentParser(description=__doc__)
for name in ('cli', 'scratch', 'fault'):
    parser.add_argument(name, type=lambda s: Path(s).resolve(strict=True))
parser.add_argument('modes', nargs='+', choices=('before-sync', 'after-sync', 'stock-error', 'sync-error', 'export', 'export-error',
                              'peer-sync', 'peer-sync-error', 'pressure-before', 'pressure-drain',
                              'pressure-export', 'pressure-error', 'snapshot', 'snapshot-error'))
args = parser.parse_args()
if (os.geteuid() != 0 or os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt')
        or not args.scratch.is_mount() or any(Path('/run/tidefs').iterdir())
        or any(Path('/sys/fs/fuse/connections').iterdir())):
    parser.error('run in a private mount namespace with dedicated scratch and no other TideFS or FUSE mounts')
for mode in args.modes:
    run(args, mode)
