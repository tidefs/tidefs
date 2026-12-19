#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check shared-mapping sync and clean read-only file sync on Linux FUSE."""
import errno
import hashlib
import mmap
import os
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


if not __debug__ or len(sys.argv) not in (5, 6):
    sys.exit('usage: python3 -I run.py TIDEFSCTL SCRATCH PROFILE CACHE [FAULT_SO] (without -O)')
cli = Path(sys.argv[1]).resolve(strict=True)
if not cli.is_file() or not os.access(cli, os.X_OK):
    sys.exit(f'not an executable: {cli}')
profile, cache = sys.argv[3:5]
fault_hook = Path(sys.argv[5]).resolve(strict=True) if len(sys.argv) == 6 else None
assert profile in ('strict', 'writeback') and cache in ('off', 'on')
assert fault_hook is None or profile == 'writeback'
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE'],
                       text=True, timeout=5).strip() == 'tmpfs'
assert not any(Path('/run/tidefs').iterdir())
case = Path(tempfile.mkdtemp(prefix='mmap-', dir=sys.argv[2]))
mount = case / 'mnt'
mount.mkdir()
member = case / 'member.img'
with member.open('xb') as f:
    f.truncate(256 << 20)
name = 's3mmap' + case.name.removeprefix('mmap-')
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('LD_PRELOAD', None)
owner = None


def ctl(*args):
    p = sp.run([cli, *args], env=env, capture_output=True, timeout=40)
    if p.returncode:
        raise RuntimeError((args, p.returncode, p.stdout, p.stderr))


def mount_pool(phase, mode):
    global owner
    log = case / (phase + '.log')
    with log.open('xb') as out:
        owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                          '--mountpoint', mount, '--coherency', profile, *mode, '--devices', member],
                         stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=owner_env if phase == 'live' else env)
    end = time.monotonic() + 20
    while not os.path.ismount(mount) and owner.poll() is None and time.monotonic() < end:
        time.sleep(0.03)
    assert owner.poll() is None and os.path.ismount(mount), log.read_text()
    fs, options = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'FSTYPE,OPTIONS'],
                                  text=True, timeout=5).split()
    assert fs == 'fuse' and ('ro' if '--read-only' in mode else 'rw') in options.split(',')
    # Wait for the admin endpoint and a kernel lookup reply.
    end = time.monotonic() + 8
    while True:
        status = sp.run([cli, 'pool', 'status', name], env=env, capture_output=True,
                        timeout=5)
        assert owner.poll() is None, (phase, owner.returncode, log.read_text())
        if status.returncode != 0:
            assert time.monotonic() < end, (status.stderr, log.read_text())
            time.sleep(0.03)
            continue
        try:
            os.stat(mount / '.tidefs-readiness-miss')
        except FileNotFoundError:
            break
        except OSError as e:
            if e.errno != errno.ENOTCONN or time.monotonic() >= end:
                raise
            time.sleep(0.03)
        else:
            raise AssertionError('readiness sentinel unexpectedly exists')


def sync_dir():
    fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


print('fixture:', case, profile, cache, flush=True)
path = mount / 'payload'
page = mmap.PAGESIZE
base = hashlib.shake_256(b'shared mapping seed').digest(5 * page + 37)
expected = bytearray(base)
expected[page - 2:page + 6] = b'crossing'
expected[-7:] = b'EOFTAIL'
fd, peer, shared = None, None, None
try:
    fault = fault_hook is not None
    owner_env = env.copy()
    if fault:
        owner_env.update(LD_PRELOAD=str(fault_hook), TIDEFS_TEST_MMAP_ARM=str(case / 'inject'),
                         TIDEFS_TEST_MMAP_MEMBER=str(member), TIDEFS_TEST_MMAP_HIT=str(case / 'injected'))
    ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
    mount_pool('live', ['--writeback-cache'] if cache == 'on' else [])
    with (mount / 'guard').open('xb', buffering=0) as guard:
        assert guard.write(b'independent guard') == 17
        os.fsync(guard.fileno())
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
    assert os.write(fd, base) == len(base)
    os.fsync(fd)
    sync_dir()
    peer = os.open(path, os.O_RDONLY)
    if profile == 'strict':
        try:
            mmap.mmap(fd, len(base), flags=mmap.MAP_SHARED)
        except OSError as err:
            assert err.errno == errno.ENODEV, err
        else:
            raise AssertionError('Strict unexpectedly admitted a shared mapping')
    else:
        shared = mmap.mmap(fd, len(base), flags=mmap.MAP_SHARED)
    if shared is None:
        print('Strict refused the mapping before delivery', flush=True)
    else:
        private = mmap.mmap(fd, len(base), flags=mmap.MAP_PRIVATE)
        private[2 * page:2 * page + 4] = b'HIDE'
        private.flush()
        private.close()
        assert os.pread(peer, len(base), 0) == base
        shared[page - 2:page + 6] = b'crossing'
        shared[-7:] = b'EOFTAIL'
        if fault:
            (case/'inject').touch()
            try:
                shared.flush(0, 2 * page)
            except OSError as err:
                assert err.errno == errno.EIO, err
            else:
                raise AssertionError('MS_SYNC acknowledged a failed member barrier')
            print('MS_SYNC returned EIO after', (case/'injected').read_text().strip(), flush=True)
            try:
                os.fsync(fd)
            except OSError as err:
                assert err.errno == errno.EIO, err
            else:
                raise AssertionError('file sync succeeded against unsafe owner')
        else:
            shared.flush(0, 2 * page)
            shared.flush(5 * page, 37)
            print('both MS_SYNC calls returned', flush=True)
    owner.kill()
    assert owner.wait(timeout=12) == -signal.SIGKILL
    if shared is not None:
        shared.close()
        shared = None
    for handle in (peer, fd):
        try:
            os.close(handle)
        except OSError as err:
            if err.errno != errno.ENOTCONN:
                raise
    peer = fd = None
    owner = None
    sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
    with member.open('rb', buffering=0) as image:
        before = hashlib.file_digest(image, 'sha256').digest()
    mount_pool('cold', ['--read-only'])
    assert sorted(p.name for p in mount.iterdir()) == ['guard', 'payload']
    assert (mount / 'guard').read_bytes() == b'independent guard'
    actual = path.read_bytes()
    if fault or profile == 'strict':
        expected = base
    if actual != expected:
        print('lost acknowledged bytes at:', [i for i,(wanted,read) in enumerate(zip(expected,actual))
                                               if wanted != read][:32], len(actual), flush=True)
        sys.exit(42)
    assert path.stat().st_size == len(base)
    with path.open('rb', buffering=0) as readonly:
        for name_of_sync, sync in (('fsync', os.fsync), ('fdatasync', os.fdatasync)):
            try:
                sync(readonly.fileno())
            except OSError as err:
                raise AssertionError(f'read-only {name_of_sync} unexpectedly failed: {err}') from err
            print('read-only', name_of_sync, 'OK', flush=True)
        if profile == 'writeback':
            with mmap.mmap(readonly.fileno(), len(base), flags=mmap.MAP_SHARED, prot=mmap.PROT_READ) as mapping:
                mapping.flush()
                print('read-only MS_SYNC OK', flush=True)
    sync_dir()
    try:
        os.open(path, os.O_WRONLY)
    except OSError as err:
        assert err.errno == errno.EROFS, err
    else:
        raise AssertionError('read-only mount accepted an open for write')
    ctl('pool', 'export', name)
    assert owner.wait(timeout=12) == 0 and not os.path.ismount(mount)
    owner = None
    with member.open('rb', buffering=0) as image:
        assert hashlib.file_digest(image, 'sha256').digest() == before
    print('MMAP-DURABILITY-PASS', profile, cache, 'fault' if fault else 'default', flush=True)
finally:
    if sys.exc_info()[0] is not None:
        for log in sorted(case.glob('*.log')):
            print(log.name, log.read_text()[-4096:], flush=True)
    if owner is not None and owner.poll() is None:
        owner.kill()
        owner.wait(timeout=12)
    if shared is not None:
        shared.close()
    for handle in (peer, fd):
        if handle is not None:
            try:
                os.close(handle)
            except OSError as err:
                if err.errno != errno.ENOTCONN:
                    raise
    if os.path.ismount(mount):
        sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
    assert not os.path.ismount(mount)
