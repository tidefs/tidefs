# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Convert a synced file reservation with named block writes or mounted fill."""
import argparse
import errno
import hashlib
import mmap
import os
from pathlib import Path
import random
import secrets
import subprocess as sp
import sys

# Under -I, explicitly import the trusted sibling fixtures from this checkout.
here = Path(__file__).resolve().parent
sys.path[:0] = [str(here), str(here.parent / 'standalone-zvol-read')]
from run import NamedVolume
from release import shared, status

BLOCK = 4096

# Member size, file size, block write size, repeat count, successful FLUSHes.
CASES = {
    'small': (16 << 20, BLOCK, BLOCK, 48, 921),
    'large': (32 << 20, 12 << 20, 64 << 10, 32, 122),
    'page-fill': (32 << 20, BLOCK, 64 << 10, 32, 0),
    'page-mixed-fill': (32 << 20, BLOCK, 64 << 10, 32, 122),
    'one-fill': (32 << 20, 1 << 20, 64 << 10, 32, 0),
    'one-mixed-fill': (32 << 20, 1 << 20, 64 << 10, 32, 122),
    'large-fill': (32 << 20, 12 << 20, 64 << 10, 32, 0),
    'large-mixed-fill': (32 << 20, 12 << 20, 64 << 10, 32, 122),
}


def fill_member(mount, rng, member_bytes):
    unit = 128 << 10
    expected = bytearray()
    fd = os.open(mount / 'fill', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        for _ in range(member_bytes // unit):
            body = rng.randbytes(unit)
            try:
                written = os.pwrite(fd, body, len(expected))
            except OSError as error:
                if error.errno != errno.ENOSPC:
                    raise
                break
            os.fsync(fd)
            expected.extend(body[:written])
            if written < unit:
                break
        else:
            raise AssertionError('the member never refused new file growth')
    finally:
        os.close(fd)
    # A saturated result must still admit useful unrelated growth. The
    # fixture's minimum is not a general capacity guarantee.
    assert len(expected) >= 1 << 20
    assert (mount / 'fill').read_bytes() == expected
    print('SYNCED-FILL-BYTES', len(expected), flush=True)
    return expected


def run(cli, case, profile, geometry, cut_before_sync):
    size, grant_size, grain, repeat, acknowledged = CASES[geometry]
    case.mkdir(mode=0o700)
    mount = case / 'mnt'
    mount.mkdir()
    image = case / 'member.img'
    env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
    pool = 'grant' + secrets.token_hex(4)

    def ctl(*args):
        return sp.check_output([cli, *args], env=env, text=True, timeout=60)

    def mounted():
        return sp.run(['findmnt', '-rn', '-M', mount], stdout=sp.DEVNULL, timeout=5).returncode == 0

    def finish(owner, *, kill):
        if owner.poll() is None:
            if kill:
                owner.kill()
            else:
                ctl('pool', 'export', pool)
        assert owner.wait(timeout=45) == (-9 if kill else 0)
        if mounted():
            sp.run(['umount', '-l', mount], check=True, timeout=5)

    def start(tag, member, *, readonly=False):
        log = case / f'{tag}.log'
        flags = ['--read-only'] if readonly else []
        with log.open('xb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, *flags, '--foreground', '--mountpoint',
                              mount, '--coherency', profile, '--devices', member], env=env,
                             stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        try:
            def ready():
                assert owner.poll() is None, log.read_text()
                return mounted() and status(cli, pool)
            shared.block.wait_for(ready, log.read_text)
        except BaseException:
            finish(owner, kill=True)
            raise
        return owner, log

    def image_digest():
        with image.open('rb') as raw:
            return hashlib.file_digest(raw, 'sha256').digest()

    rng = random.Random(104)
    file_bytes = rng.randbytes(grant_size)
    guard_bytes = rng.randbytes(8192)
    expected = bytearray(size)
    named = NamedVolume(cli, ctl, case, env, pool)
    # The existing fixtures own device attachment, disk identity and cleanup.
    sys.modules[NamedVolume.__module__].VOLUME_BYTES = size
    shared.fixture.MEMBER = size
    with shared.fixture.loop_device(image) as member:
        ctl('pool', 'create', pool, '--no-mount', '--zero', '--devices', member)
        ctl('volume', 'create', named.name, '--size', str(size), '--devices', member)
        owner, log = start('live', member)
        failure = None
        try:
            with (mount / 'guard').open('xb') as guard:
                guard.write(guard_bytes)
                guard.flush()
                os.setxattr(guard.fileno(), 'user.grant_guard', b'preserve')
                os.fsync(guard.fileno())
            with (mount / 'grant').open('xb') as grant:
                os.posix_fallocate(grant.fileno(), 0, grant_size)
                os.fsync(grant.fileno())
            fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            assert (mount / 'grant').stat().st_blocks * 512 >= grant_size
            named.attach('keep-live', owner_log=log)
            with shared.block.direct(named.device, os.O_RDWR) as fd, mmap.mmap(-1, grain) as page:
                for i in range(acknowledged):
                    off = (i % 16 if i < repeat else i - repeat + 16) * grain
                    page[:] = rng.randbytes(grain)
                    assert os.pwritev(fd, [page], off) == grain
                    os.fsync(fd)
                    expected[off:off + grain] = page[:]
            filled = fill_member(mount, rng, size) if geometry.endswith('-fill') else None
            assert (mount / 'grant').read_bytes() == bytes(grant_size)
            fd = os.open(mount / 'grant', os.O_RDWR | os.O_CLOEXEC)
            try:
                assert os.pwrite(fd, file_bytes, 0) == grant_size
                if not cut_before_sync:
                    try:
                        os.fsync(fd)
                    except OSError as error:
                        failure = error
                # Do not let close or export flush more accepted bytes.
                owner.kill()
                owner.wait(timeout=45)
            finally:
                try:
                    os.close(fd)
                except OSError as error:
                    if owner.returncode != -9 or error.errno != errno.ENOTCONN:
                        raise
        finally:
            finish(owner, kill=True)
            named.close(killed=True)
        before = image_digest()
        owner, _ = start('cold-ro', member, readonly=True)
        try:
            if cut_before_sync:
                actual = (mount / 'grant').read_bytes()
                assert len(actual) == grant_size
                # Earlier requests may have selected an exact byte prefix;
                # the conversion boundary need not be block-aligned.
                selected = len(actual.rstrip(b'\x00'))
                assert actual[:selected] == file_bytes[:selected], selected
                print('COLD-CONVERSION-PREFIX', selected, flush=True)
            elif failure is None:
                assert (mount / 'grant').read_bytes() == file_bytes
            if filled is not None:
                assert (mount / 'fill').read_bytes() == filled
            assert (mount / 'guard').read_bytes() == guard_bytes
            assert os.getxattr(mount / 'guard', 'user.grant_guard') == b'preserve'
        finally:
            finish(owner, kill=False)
        assert image_digest() == before, 'read-only FUSE import wrote the member'
        named.attach('cold-block', member=member)
        try:
            with shared.block.direct(named.device, os.O_RDONLY) as fd, mmap.mmap(-1, size) as actual:
                assert os.preadv(fd, [actual], 0) == size and actual[:] == expected
        finally:
            named.close()
        image.unlink()
    if failure is not None:
        raise failure
    result = 'RESERVED-FILE-PREFIX-PASS' if cut_before_sync else 'RESERVED-FILE-SYNC-PASS'
    print(result, profile, geometry, acknowledged,
          hashlib.sha256(expected).hexdigest(), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path, help='new case directory in a private scratch filesystem')
    parser.add_argument('profile', choices=('strict', 'writeback'))
    parser.add_argument('--case', choices=CASES, default='small')
    parser.add_argument('--cut-before-sync', action='store_true')
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    assert __debug__ and os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    existing = shared.block.ublk_devices()
    assert shared.command('sha256sum', cli).split()[0] == args.sha256
    run(cli, args.scratch.resolve(), args.profile, args.case, args.cut_before_sync)
    assert shared.block.ublk_devices() == existing
