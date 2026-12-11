# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import mmap
import os
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


FILE_BYTES = 4 << 20
FILE_COUNT = 72
FIRST_WRITE_BYTES = 128 << 10


def contents(phase, name):
    return hashlib.shake_256(f'{phase}:{name}'.encode()).digest(FILE_BYTES)


def metadata(path):
    info = path.stat()
    return (info.st_ino, info.st_mode, info.st_uid, info.st_gid,
            {name: os.getxattr(path, name) for name in os.listxattr(path)})


def sync(path):
    fd = os.open(path, os.O_RDONLY | (os.O_DIRECTORY if path.is_dir() else 0))
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def test(cli, scratch, profile, passes, loop_member, first_write, truncate_donor):
    case = Path(tempfile.mkdtemp(prefix=f'full-copy-{profile}-', dir=scratch))
    print('fixture:', case, flush=True)
    mount = case / 'mnt'
    mount.mkdir()
    image = case / 'member.img'
    member = image
    loop = None
    sources = []
    pool = 'copy' + secrets.token_hex(5)
    env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
    owner = None

    def ctl(*args):
        return sp.run([cli, *args], env=env, check=True, timeout=60)

    def start(phase, flags=()):
        nonlocal owner
        with (case / f'{phase}.log').open('xb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                              mount, '--coherency', profile,
                              *flags, '--devices', member], env=env, stdin=sp.DEVNULL,
                             stdout=out, stderr=sp.STDOUT)
        deadline = time.monotonic() + 30
        while owner.poll() is None and time.monotonic() < deadline:
            if os.path.ismount(mount):
                fs, options = sp.check_output(['findmnt', '-rn', '-M', mount, '-o',
                                              'FSTYPE,OPTIONS'], timeout=5, text=True).split()
                assert fs == 'fuse' and ('ro' if flags else 'rw') in options.split(',')
                assert mount.stat().st_ino == 1
                status = sp.run([cli, 'pool', 'status', pool], env=env, timeout=5,
                                stdout=sp.DEVNULL, stderr=sp.DEVNULL)
                if status.returncode == 0:
                    return
            time.sleep(0.05)
        raise AssertionError(('mount did not become ready', phase, owner.poll()))

    root = mount / 'subdir'
    dest = root / 'filler'
    guard = root / 'nested' / 'retained'
    guard_bytes = b'first acknowledged ACL image'

    def guard_image():
        return tuple(metadata(p) for p in (root, guard.parent, guard)), guard.read_bytes()

    def copy_tree(source, number):
        result = sp.run(['cp', '-rf', source, root], env=env,
                        capture_output=True, timeout=220)
        (case / f'{number:03}-{source.parent.name}.stderr').write_bytes(result.stderr)
        errors = result.stderr.splitlines()
        assert result.returncode == 1 and errors, (result.returncode, result.stderr)
        assert all(line.endswith(b': No space left on device') for line in errors), errors
        copied = {p.name: (p.stat().st_size, metadata(p)) for p in dest.iterdir()}
        assert copied.keys() == set(os.listdir(source)), 'missing output from copy'
        print('pass:', number, source.parent.name, 'bytes:', sum(size for size, _ in copied.values()),
              'full files:', sum(size == FILE_BYTES for size, _ in copied.values()), flush=True)
        return copied

    def verify_image(expected, phase_for):
        assert {path.name for path in dest.iterdir()} == expected.keys()
        for name, (size, attrs) in expected.items():
            path = dest / name
            data = path.read_bytes()
            assert len(data) == size, ('wrong length', name, size, len(data))
            assert data == contents(phase_for(name), name)[:size], ('wrong bytes', name)
            assert metadata(path) == attrs, ('wrong metadata', name)

    def first_replacement(first):
        name = min(name for name, (size, _) in first.items() if size == FILE_BYTES)
        path = dest / name
        payload = contents('second', name)[:FIRST_WRITE_BYTES]
        # Bypass the Linux writeback cache in both FUSE profiles. A successful
        # pwrite must acknowledge the real write, not just dirty kernel pages.
        with mmap.mmap(-1, FIRST_WRITE_BYTES) as aligned:
            aligned[:] = payload
            fd = os.open(path, os.O_WRONLY | os.O_DIRECT)
            try:
                os.ftruncate(fd, 0)
                try:
                    written = os.pwrite(fd, aligned, 0)
                except OSError as error:
                    if error.errno != errno.ENOSPC:
                        raise
                    assert os.fstat(fd).st_size == 0, ('refusal changed EOF', name)
                    raise AssertionError(('first write after successful truncate returned ENOSPC',
                                          name, FIRST_WRITE_BYTES)) from error
                assert written == FIRST_WRITE_BYTES, ('short first write', name, written)
                os.fsync(fd)
            finally:
                os.close(fd)
        print('first replacement bytes:', written, name, flush=True)
        return name

    try:
        for phase in ('first', 'second'):
            source = case / phase / 'filler'
            sources.append(source)
            source.mkdir(parents=True)
            for n in range(FILE_COUNT):
                name = f'blob-{n:03}'
                (source / name).write_bytes(contents(phase, name))
        assert os.listdir(sources[0]) == os.listdir(sources[1]), 'copy source order differs'
        with image.open('xb') as f:
            f.truncate(256 << 20)
        if loop_member:
            loop = sp.check_output(['losetup', '--find', '--show', image],
                                   text=True, timeout=15).strip()
            member = Path(loop)
            sp.run(['udevadm', 'settle'], check=True, timeout=30)
            ctl('pool', 'create', pool, '--no-mount', '--zero', '--devices', member)
        else:
            ctl('pool', 'create', pool, '--file-devices', '--no-mount', '--devices', member)
        start('live')
        root.mkdir(mode=0o750)
        sp.run(['setfacl', '-dm', 'u:65534:rwx,g::rwx,o::r-x,m::rwx', root],
               env=env, check=True, timeout=10)
        guard.parent.mkdir(mode=0o771)
        guard.write_bytes(guard_bytes)
        os.setxattr(guard, 'user.copy_guard', b'unchanged!')
        sync(guard)
        saved_guard = guard_image()
        assert 'system.posix_acl_default' in os.listxattr(root)
        assert 'system.posix_acl_access' in os.listxattr(guard)
        first = copy_tree(sources[0], 1)
        assert any(size == FILE_BYTES for size, _ in first.values())
        if first_write:
            current = first.copy()
            if truncate_donor:
                # Choose a different full file, retain its inode and check
                # its empty image across both imports with the replacement.
                donor = sorted(name for name, (size, _) in first.items() if size == FILE_BYTES)[1]
                os.truncate(dest / donor, 0)
                current[donor] = 0, first[donor][1]
                print('additional truncate:', donor, flush=True)
            replaced = first_replacement(first)
            current[replaced] = FIRST_WRITE_BYTES, first[replaced][1]
        else:
            # No sync, sleep, remount or maintenance request between copies.
            for number in range(2, passes + 1):
                source = sources[(number - 1) % 2]
                current = copy_tree(source, number)
                for file, (_, attrs) in first.items():
                    assert current[file][1] == attrs, ('replacement changed metadata', number, file)
                assert guard_image() == saved_guard
                short = [(file, size, current[file][0]) for file, (size, _) in first.items()
                         if current[file][0] < size]
                assert not short, ('false exhaustion after successful truncate', number,
                                   len(short), short[:12])

        def phase_for(name):
            if first_write:
                return 'second' if name == replaced else 'first'
            return source.parent.name

        verify_image(current, phase_for)
        for path in dest.iterdir():
            sync(path)
        for path in (dest, guard.parent, root, mount):
            sync(path)
        verify_image(current, phase_for)
        assert guard_image() == saved_guard
        owner.kill()
        assert owner.wait(timeout=12) == -signal.SIGKILL
        owner = None
        sp.run(['fusermount3', '-u', mount], check=True, timeout=10)
        start('cold-writable')
        verify_image(current, phase_for)
        assert guard_image() == saved_guard

        # Replace an existing same-size xattr. Do not require the full Pool to
        # allocate a new file to prove the recovered writer is usable.
        new_guard_value = b'after-cold'
        assert len(new_guard_value) == len(os.getxattr(guard, 'user.copy_guard'))
        os.setxattr(guard, 'user.copy_guard', new_guard_value, os.XATTR_REPLACE)
        sync(guard)
        assert os.getxattr(guard, 'user.copy_guard') == new_guard_value
        (saved_root, saved_parent, (*guard_stat, guard_xattrs)), guard_data = saved_guard
        expected_attrs = dict(guard_xattrs)
        expected_attrs['user.copy_guard'] = new_guard_value
        new_guard_image = ((saved_root, saved_parent, (*guard_stat, expected_attrs)), guard_data)
        assert guard_image() == new_guard_image
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=12) == 0 and not os.path.ismount(mount)
        owner = None
        start('cold-read-only', ['--read-only'])
        verify_image(current, phase_for)
        assert guard_image() == new_guard_image
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=12) == 0 and not os.path.ismount(mount)
        owner = None
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=12)
        if os.path.ismount(mount):
            sp.run(['fusermount3', '-u', mount], check=True, timeout=10)
        assert not os.path.ismount(mount)
        if loop is not None:
            sp.run(['losetup', '--detach', loop], check=True, timeout=15)
            sp.run(['udevadm', 'settle'], check=True, timeout=30)
            assert not sp.check_output(['losetup', '--associated', image], timeout=10).strip()
        image.unlink(missing_ok=True)
        for source in sources:
            if source.is_dir():
                for path in source.iterdir():
                    path.unlink()
    carrier = 'loop' if loop_member else 'file'
    if first_write:
        print('FUSE-FIRST-TRUNCATE-WRITE-RECOVERY-PASS', profile, carrier, flush=True)
    else:
        print('FUSE-FULL-COPY-REUSE-RECOVERY-PASS', profile, passes, carrier, flush=True)


if not __debug__:
    sys.exit('run with asserts enabled (without -O)')
parser = argparse.ArgumentParser(description='Check full mounted copy and cold recovery')
parser.add_argument('cli', type=Path)
parser.add_argument('scratch', type=Path)
parser.add_argument('profile', choices=('strict', 'writeback'))
mode = parser.add_mutually_exclusive_group()
mode.add_argument('--passes', type=int, default=2)
mode.add_argument('--first-write', action='store_true',
                  help='check the first write after a single truncate instead of a second copy')
parser.add_argument('--loop-member', action='store_true')
parser.add_argument('--truncate-donor', action='store_true',
                    help='truncate a second full file before the first-write check')
args = parser.parse_args()
if args.truncate_donor and not args.first_write:
    parser.error('--truncate-donor requires --first-write')
if args.passes < 2:
    parser.error('--passes must be at least 2')
cli = args.cli.resolve(strict=True)
scratch = args.scratch.resolve(strict=True)
if not cli.is_file() or not os.access(cli, os.X_OK) or not scratch.is_dir():
    parser.error('expected an executable tidefsctl and an existing private scratch directory')
test(cli, scratch, args.profile, args.passes, args.loop_member, args.first_write,
     args.truncate_donor)
