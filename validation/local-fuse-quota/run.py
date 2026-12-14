#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import json
import os
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description='Distinguish dataset quota from physical capacity on Linux FUSE.')
parser.add_argument('binary', type=Path)
backend = parser.add_mutually_exclusive_group()
backend.add_argument('--loop', action='store_true', help='attach a fresh Linux loop member')
backend.add_argument('--uneven-mirror', dest='copies', action='store_const', const=2,
                     help='check two-copy space on 512, 64 and 64 MiB file members')
backend.add_argument('--uneven-triple', dest='copies', action='store_const', const=3,
                     help='check three-copy space on 512, 256, 64 and 64 MiB file members')
parser.add_argument('--inherited', action='store_true', help='inherit the parent quota and kill the owner before reopening')
parser.add_argument('--expect-collapsed', action='store_true', help='negative control on the old package')
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
MIB = 1 << 20
PAGE = 4096
LIMIT = MIB


def ctl(*args):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, p
    return p.stdout


def mounted(path):
    return sp.run(['findmnt', '-rn', '-M', path], stdout=sp.DEVNULL, timeout=8).returncode == 0


def refuse_reservation(fd, length, want, reason):
    size = os.fstat(fd).st_size
    try:
        os.posix_fallocate(fd, 0, length)
    except OSError as e:
        assert e.errno == want, (reason, length, e)
    else:
        raise AssertionError((reason, length, 'unexpected reservation success'))
    assert os.fstat(fd).st_size == size
    print(reason, errno.errorcode[want], flush=True)


def extend(fd, offset, want, reason):
    try:
        count = os.pwrite(fd, b'Z' * PAGE, offset)
    except OSError as e:
        assert e.errno == want, (reason, offset, e)
    else:
        raise AssertionError((reason, offset, 'unexpected write success', count))
    print(reason, errno.errorcode[want], flush=True)


def mirror_space(pool, mountpoint, phase):
    fs = os.statvfs(mountpoint)
    listing = json.loads(ctl('dataset', 'list', '--pool', pool, '--json'))
    root, = [item for item in listing['items'] if item['name'] == pool]
    status = json.loads(ctl('pool', 'status', pool, '--json'))
    assert status['members_expected'] == status['members_present'] == args.copies + 1
    carrier = status['carrier_statfs']
    sample = (fs.f_bavail * fs.f_frsize, root['available'],
              carrier['avail_blocks'] * carrier['fragment_size'])
    print('MIRROR-AVAILABLE', phase, *sample, flush=True)
    return sample


def run(root, devices, file_device):
    pool = 'qquota' + secrets.token_hex(4)
    parent = pool + '/limited'
    target = parent + '/child' if args.inherited else parent
    members = ('--devices', *devices)
    backing = ('--file-devices',) if file_device else ()
    if args.copies:
        backing += ('--redundancy', f'replicated={args.copies}')
        samples = []
    ctl('pool', 'create', pool, '--no-mount', *backing, *members)
    ctl('filesystem', 'create', parent, '--no-mount', '--property', f'space.quota={LIMIT}', *members)
    if args.inherited:
        ctl('filesystem', 'create', target, '--no-mount', *members)
    paths = [root / n for n in ('root', 'limited')]
    for path in paths:
        path.mkdir()
    root_mnt, limited = paths
    log = root / 'owner.log'

    def start():
        with log.open('wb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                              root_mnt, *members], env=env, stdout=out, stderr=sp.STDOUT)
        until = time.monotonic() + 15
        while time.monotonic() < until and owner.poll() is None:
            if mounted(root_mnt):
                return owner
            time.sleep(.025)
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=15)
        raise AssertionError(log.read_text())

    def export(owner):
        ctl('filesystem', 'umount', target)
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted(root_mnt)

    expected = errno.ENOSPC if args.expect_collapsed else errno.EDQUOT
    owner = start()
    try:
        ctl('filesystem', 'mount', target, limited)
        if args.copies:
            samples.append(mirror_space(pool, root_mnt, 'mounted'))
        quota = ctl('filesystem', 'get', target, 'space.quota')
        if args.inherited:
            assert 'inherited from' in quota, quota
        data = hashlib.shake_256(b'tidefs quota acceptance bytes').digest(PAGE)
        path = limited / 'file'
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
        try:
            assert os.pwrite(fd, data, 0) == PAGE
            os.fsync(fd)
            fs = os.statvfs(root_mnt)
            assert fs.f_bavail * fs.f_frsize > 8 * LIMIT
            assert os.statvfs(limited).f_bavail < fs.f_bavail
            assert os.fstat(fd).st_size == PAGE
            refuse_reservation(fd, 2 * LIMIT, expected, 'QUOTA-RESERVATION')
            refuse_reservation(fd, 512 * MIB, errno.ENOSPC, 'BOTH-LIMITS-RESERVATION')
            assert os.pread(fd, PAGE, 0) == data
            # Fill with allocated bytes, not sparse logical EOF. A large
            # refusal may leave room for a page. Count every returned prefix.
            accepted = bytearray(data)
            used = PAGE
            for stride in (32 * PAGE, PAGE):
                chunk = hashlib.shake_256(b'tidefs quota data chunk').digest(stride)
                while used < 2 * LIMIT:
                    try:
                        count = os.pwrite(fd, chunk, used)
                    except OSError as e:
                        assert e.errno == expected, ('quota write', used, e)
                        break
                    assert 0 < count <= stride
                    accepted.extend(chunk[:count])
                    used += count
                else:
                    raise AssertionError('configured quota did not stop growth')
            extend(fd, used, expected, 'QUOTA-WRITE')
            assert os.pread(fd, PAGE, 0) == data
            os.fsync(fd)
            original = path.read_bytes()
            assert original == accepted
        finally:
            os.close(fd)
        if args.copies:
            # At least one copy needs the two small members. Defer the
            # verdict so a bad grant also crosses reopen.
            grant = root_mnt / 'outside'
            with grant.open('xb') as f:
                try:
                    os.posix_fallocate(f.fileno(), 0, 160 * MIB)
                except OSError as e:
                    assert e.errno == errno.ENOSPC, e
                    granted = False
                else:
                    granted = True
                os.fsync(f.fileno())
                before = os.fstat(f.fileno())
                print('MIRROR-RESERVATION', 'accepted' if granted else 'ENOSPC',
                      before.st_size, before.st_blocks, flush=True)
        if args.inherited:
            owner.kill()
            assert owner.wait(timeout=15) == -9
            for mountpoint in reversed(paths):
                if mounted(mountpoint):
                    sp.run(['fusermount3', '-u', mountpoint], check=True, timeout=10)
        else:
            export(owner)
        owner = start()
        ctl('filesystem', 'mount', target, limited)
        if args.copies:
            samples.append(mirror_space(pool, root_mnt, 'reopened'))
            after = grant.stat()
            print('MIRROR-RESERVATION reopened', after.st_size, after.st_blocks, flush=True)
        fd = os.open(path, os.O_RDWR)
        try:
            assert path.read_bytes() == original
            extend(fd, used, expected, 'COLD-QUOTA-WRITE')
            assert path.read_bytes() == original
        finally:
            os.close(fd)
        # Same mounted owner/device, unlimited sibling: exhausting admission with
        # one oversized reservation cannot be mistaken for a logical limit.
        with (root_mnt / 'space').open('xb') as unlimited:
            assert os.fstat(unlimited.fileno()).st_size == 0
            refuse_reservation(unlimited.fileno(), 512 * MIB, errno.ENOSPC,
                               'UNLIMITED-POOL-RESERVATION')
        print('RECOVERED-BYTES', len(original), hashlib.sha256(original).hexdigest(), flush=True)
        export(owner)
        if args.copies:
            assert not granted, '160 MiB granted with at most 128 MiB for the last copy'
            assert before.st_size == after.st_size == before.st_blocks == after.st_blocks == 0
            outside = sum(sorted(device.stat().st_size for device in devices)[:2])
            for sample in samples:
                assert len(set(sample)) == 1 and 0 < sample[0] <= outside, (sample, outside)
    finally:
        if owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        for path in reversed(paths):
            if mounted(path):
                sp.run(['umount', path], check=True, timeout=10)


with tempfile.TemporaryDirectory(prefix='tidefs-local-quota-') as scratch:
    root = Path(scratch)
    if args.copies:
        sizes = (512, 64, 64) if args.copies == 2 else (512, 256, 64, 64)
    else:
        sizes = (256 if args.loop else 128,)
    images = [root / f'member-{i}' for i in range(len(sizes))]
    for image, size in zip(images, sizes):
        with image.open('xb') as f:
            f.truncate(size * MIB)
    if args.loop:
        loop = sp.check_output(['losetup', '--find', '--show', images[0]], text=True, timeout=10).strip()
        try:
            sp.run(['udevadm', 'settle', '--timeout=12'], check=True, timeout=15)
            run(root, [loop], file_device=False)
        finally:
            sp.run(['losetup', '--detach', loop], check=True, timeout=10)
    else:
        run(root, images, file_device=True)
print('REPRODUCED-QUOTA-ERRNO-COLLAPSE' if args.expect_collapsed else 'QUOTA-ERRNO-PASS', flush=True)
