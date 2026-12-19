#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check rename preflight and owner-loss recovery on a disposable FUSE mount."""
import errno
import hashlib
import os
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


if not __debug__ or len(sys.argv) != 5:
    sys.exit('usage: python3 -I run.py TIDEFSCTL SCRATCH strict|writeback old|fixed|clean')
cli = Path(sys.argv[1]).resolve(strict=True)
profile, mode = sys.argv[3:]
assert cli.is_file() and os.access(cli, os.X_OK)
assert profile in ('strict', 'writeback') and mode in ('old', 'fixed', 'clean')
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE'],
                       text=True, timeout=5).strip() == 'tmpfs'
assert not any(Path('/run/tidefs').iterdir())
case = Path(tempfile.mkdtemp(prefix='parent-', dir=sys.argv[2]))
mount, member, arm = (case / path for path in ('mnt', 'member.img', 'read-error'))
pending = arm.with_suffix(".pending")
mount.mkdir()
with member.open('xb') as f:
    f.truncate(128 << 20)
name = 's3parent' + case.name.removeprefix('parent-')
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('TIDEFS_TEST_RENAME_PARENT_GETATTR_EIO', None)
env.pop('LD_PRELOAD', None)
owner = None


def ctl(*args):
    p = sp.run([cli, *args], env=env, capture_output=True, timeout=20)
    assert p.returncode == 0, (args, p.returncode, p.stdout, p.stderr)


def start(read_only=False):
    global owner
    owner_env = env.copy()
    options = ['--read-only'] if read_only else []
    if not read_only:
        if profile == 'writeback':
            options.append('--writeback-cache')
        if mode != 'clean':
            owner_env['TIDEFS_TEST_RENAME_PARENT_GETATTR_EIO'] = str(arm)
    log = case / ('cold.log' if read_only else 'owner.log')
    with log.open('xb') as out:
        owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                          '--mountpoint', mount, '--coherency', profile, *options, '--devices', member],
                         stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=owner_env)
    end = time.monotonic() + 20
    while owner.poll() is None and time.monotonic() < end:
        if os.path.ismount(mount):
            status = sp.run([cli, 'pool', 'status', name], env=env, capture_output=True, timeout=5)
            if status.returncode == 0:
                break
        time.sleep(0.03)
    else:
        raise AssertionError(log.read_text())
    fs, flags = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'FSTYPE,OPTIONS'],
                                text=True, timeout=5).split()
    assert fs == 'fuse' and ('ro' if read_only else 'rw') in flags.split(',')


def require_errno(expected, src, dst, srcdir, dstdir):
    try:
        os.rename(src, dst, src_dir_fd=srcdir, dst_dir_fd=dstdir)
    except OSError as err:
        assert err.errno == expected, (src, dst, errno.errorcode[expected], err, arm.exists())
        return errno.errorcode[err.errno]
    raise AssertionError(f'{src} -> {dst}: rename succeeded')


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def seed(path, data):
    with path.open('xb', buffering=0) as f:
        assert f.write(data) == len(data)
        os.fsync(f.fileno())
    return path.stat().st_ino


def check(path, inode, data):
    with path.open('rb', buffering=0) as f:
        assert os.fstat(f.fileno()).st_ino == inode and f.read() == data, path


def names(path, expected):
    assert sorted(p.name for p in path.iterdir()) == sorted(expected), path


def member_hash():
    with member.open('rb', buffering=0) as f:
        return hashlib.file_digest(f, 'sha256').digest()


print('fixture:', case, profile, mode, flush=True)
try:
    ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
    start()
    source, dest = mount / 'source', mount / 'dest'
    source.mkdir()
    dest.mkdir()
    guard = seed(mount / 'guard', b'independent guard')
    original, overwritten = b'source bytes' * 521, b'previous destination' * 169
    keep = seed(source / 'keep', original)
    target = seed(dest / 'target', overwritten)
    moved = seed(source / 'move', b'acknowledged rename')
    for path in (source, dest, mount):
        sync_directory(path)

    srcdir = os.open(source, os.O_RDONLY | os.O_DIRECTORY)
    dstdir = os.open(dest, os.O_RDONLY | os.O_DIRECTORY)
    try:
        # Dirfd-relative single-component names avoid pathname traversal of
        # the armed parent. Verify that every fault is consumed exactly once.
        cases = [('source-parent', srcdir, dstdir, 'target'),
                 ('destination-parent', dstdir, dstdir, 'target'),
                 ('same-parent', srcdir, srcdir, 'renamed')]
        if mode != 'clean':
            for label, armed_dir, to_dir, name_at_destination in cases:
                pending.write_text(str(os.fstat(armed_dir).st_ino))
                observed = require_errno(errno.ENOENT if mode == 'old' else errno.EIO,
                                         'keep', name_at_destination, srcdir, to_dir)
                assert not pending.exists() and not arm.exists(), f'{label}: rename did not consume the fault'
                print(label, observed, flush=True)
                names(source, ['keep', 'move'])
                names(dest, ['target'])
                check(source / 'keep', keep, original)
                check(dest / 'target', target, overwritten)
        print('missing-source', require_errno(errno.ENOENT, 'absent', 'target', srcdir, dstdir),
              flush=True)
        # One unarmed success in the same owner. Do not sync the source or
        # destination again; test the ordinary rename acknowledgement.
        os.rename('move', 'renamed', src_dir_fd=srcdir, dst_dir_fd=dstdir)
        check(dest / 'renamed', moved, b'acknowledged rename')
        owner.kill()
        assert owner.wait(timeout=12) == -signal.SIGKILL
        owner = None
    finally:
        os.close(dstdir)
        os.close(srcdir)
    sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
    before = member_hash()
    start(read_only=True)
    names(mount, ['source', 'dest', 'guard'])
    names(source, ['keep'])
    names(dest, ['target', 'renamed'])
    check(mount / 'guard', guard, b'independent guard')
    check(source / 'keep', keep, original)
    check(dest / 'target', target, overwritten)
    check(dest / 'renamed', moved, b'acknowledged rename')
    ctl('pool', 'export', name)
    assert owner.wait(timeout=12) == 0 and not os.path.ismount(mount)
    owner = None
    assert member_hash() == before
    print('RENAME-PARENT-PASS', profile, mode, flush=True)
finally:
    if sys.exc_info()[0] is not None:
        for log in sorted(case.glob('*.log')):
            print(log.name, log.read_text()[-4096:], flush=True)
    if owner is not None and owner.poll() is None:
        owner.kill()
        owner.wait(timeout=12)
    if os.path.ismount(mount):
        sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
