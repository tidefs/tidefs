#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the mounted singleton selector and its exact reopen boundary."""

import argparse
import errno
import hashlib
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

parse = argparse.ArgumentParser(description=__doc__)
parse.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
parse.add_argument('mode', choices=('clean', 'cut-first', 'cut-second', 'lose-first', 'scoped-read-error'))
parse.add_argument('--datasync', action='store_true', help='use fdatasync for the tested operation')
parse.add_argument('--scratch', type=Path, default=Path('/var/tmp'))
args = parse.parse_args()
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE'], text=True).strip() == 'tmpfs'

with tempfile.TemporaryDirectory(prefix='tidefs-selector-qa-', dir=args.scratch) as scratch:
    work = Path(scratch)
    mnt, member, arm, shim = (work / name for name in ('mnt', 'member', 'arm', 'fault.so'))
    mnt.mkdir()
    with member.open('xb') as f:
        f.truncate(256 << 20)
    sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', '-o', shim,
            Path(__file__).with_name('fault.c'), '-ldl'], check=True, timeout=15)
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    if args.mode == 'scoped-read-error':
        symbols = sp.check_output(['nm', '-nSC', args.cli], text=True, timeout=15)
        functions = [line.split()[:2] for line in symbols.splitlines()
                     if line.endswith(' tidefs_local_object_store::pool::Pool::try_reuse_scoped_file_barrier')]
        assert len(functions) == 1, functions
        env['TIDEFS_SELECTOR_QA_REUSE_START'], env['TIDEFS_SELECTOR_QA_REUSE_SIZE'] = functions[0]
    pool = 'qaselector' + secrets.token_hex(5)
    log = work / 'owner.log'
    data = hashlib.shake_256(b'new selector').digest(64 << 10)
    old = hashlib.shake_256(b'old selector').digest(len(data))
    guard = hashlib.shake_256(b'guard stays').digest(len(data))
    path = mnt / 'file'
    owner = None
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    assert not sp.check_output(['zpool', 'list', '-Ho', 'name'], text=True).strip()

    def ctl(*command):
        return sp.run([args.cli, 'pool', *command], env=env, check=True, timeout=25,
                      capture_output=True)

    def mount(*flags, fault=False):
        env_mount = env | dict(LD_PRELOAD=str(shim), TIDEFS_SELECTOR_QA_ARM=str(arm),
                               TIDEFS_SELECTOR_QA_MEMBER=str(member),
                               TIDEFS_SELECTOR_QA_MODE=args.mode) if fault else env
        with log.open('ab') as out:
            proc = sp.Popen([args.cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mnt,
                            '--options', 'noatime', *flags, '--devices', member],
                           env=env_mount, stdout=out, stderr=out)
        deadline = time.monotonic() + 15
        while proc.poll() is None and time.monotonic() < deadline:
            if os.path.ismount(mnt):
                return proc
            time.sleep(.025)
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
        raise AssertionError(log.read_text())

    def export():
        ctl('export', pool)
        assert owner.wait(timeout=15) == 0

    def detach():
        if os.path.ismount(mnt):
            sp.run(['umount', '--lazy', '--no-canonicalize', mnt], check=True, timeout=10)

    def sync(path, flags):
        fd = os.open(path, flags)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def copies():
        with member.open('rb', buffering=0) as f:
            return [os.pread(f.fileno(), 80, offset) for offset in (282624, 286720)]

    try:
        ctl('create', pool, '--no-mount', '--file-devices', '--devices', member)
        owner = mount(fault=True)
        for dest, content in ((path, old), (mnt / 'guard', guard)):
            assert dest.write_bytes(content) == len(content)
            sync(dest, os.O_RDONLY)
        sync(mnt, os.O_RDONLY | os.O_DIRECTORY)
        fenced = args.mode in ('lose-first', 'scoped-read-error')
        target = os.open(path, os.O_RDWR)
        try:
            assert os.write(target, data) == len(data)
            previous = copies()
            assert previous[0] == previous[1] and any(previous[0])
            arm.touch()
            barrier = os.fdatasync if args.datasync else os.fsync
            if args.mode == 'clean':
                barrier(target)
            else:
                for attempt in range(2 if fenced else 1):
                    try:
                        barrier(target)
                    except OSError as exc:
                        assert exc.errno in ({errno.EIO} if fenced else {errno.ENOTCONN, errno.ECONNABORTED, errno.EIO}), exc
                    else:
                        raise AssertionError((args.mode, attempt, 'unexpected sync success'))
        finally:
            try:
                os.close(target)
            except OSError as exc:
                expected = {'lose-first': (errno.EIO,), 'scoped-read-error': (errno.EIO,), 'cut-first': (errno.ENOTCONN, errno.ECONNABORTED),
                            'cut-second': (errno.ENOTCONN, errno.ECONNABORTED)}
                assert exc.errno in expected.get(args.mode, ()), exc
        current = copies()
        changed = sum(a != b for a, b in zip(previous, current))
        assert changed == {'clean': 2, 'cut-first': 0, 'cut-second': 1, 'lose-first': 2, 'scoped-read-error': 2}[args.mode]
        if args.mode == 'clean':
            export()
        elif fenced:
            if args.mode == 'lose-first':
                assert log.read_text().count('QA_LOST_FIRST_SELECTOR') == 1
                assert current.count(bytes(80)) == 1
            else:
                assert log.read_text().count('QA_SCOPED_SELECTOR_READ_ERROR') == 1
                assert current[0] == current[1] and any(current[0])
            owner.kill()
            assert owner.wait(timeout=6) == -9
            detach()
        else:
            assert owner.wait(timeout=6) == (192 if args.mode == 'cut-first' else 193)
            detach()
        owner = mount('--read-only')
        assert path.read_bytes() == (old if args.mode == 'cut-first' else data)
        assert (mnt / 'guard').read_bytes() == guard
        export()
        print(f'{args.mode}: {changed} selector copies changed; exact file and guard after reopen', flush=True)
    except BaseException:
        if log.exists():
            print(log.read_text(), flush=True)
        raise
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=6)
        detach()
