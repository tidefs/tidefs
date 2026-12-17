# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Refuse offline volume rollback to a damaged payload retained only by a snapshot."""
import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import random
import runpy
import subprocess as sp

from writes import PAGE, VOLUME, block, check_volume, command, expected, member_io, seed
from run import loop_device

fixture = runpy.run_path(str(Path(__file__).with_name('export-wake.py')))
carrier, export = fixture['carrier'], fixture['export']


def run(cli, work, control):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    pool = 'trollback' + hashlib.sha256(os.fsencode(work)).hexdigest()[:10]
    target = f'{pool}/vol'
    snap = target + '@saved'
    rng = random.Random(104)
    saved, live, guard = [rng.randbytes(PAGE) for _ in range(3)]
    backing = work / 'member.img'
    with loop_device(backing, settle=Path('/run/udev/control').is_socket()) as member:
        flags = ('--devices', member)
        command(cli, 'pool', 'create', pool, '--no-mount', *flags)
        command(cli, 'volume', 'create', target, '--size', str(VOLUME), *flags)

        def attached(label, action):
            log = work / f'{label}.log'
            with carrier(cli, target, member, log) as (owner, dev):
                action(dev)
                export(cli, pool)
                assert owner.wait(timeout=10) == 0, log.read_text()

        attached('saved', lambda disk: seed(disk, saved, guard))
        command(cli, 'snapshot', 'create', snap, *flags)
        attached('live', lambda disk: seed(disk, live, guard))

        def scrub(ok):
            reply = sp.run([cli, 'snapshot', 'scrub', snap, '--json', *flags],
                           capture_output=True, text=True, timeout=30)
            row = json.loads(reply.stdout)
            assert row['pass'] is ok and reply.returncode == int(not ok), reply
            return row

        scrub(True)
        with backing.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            pos = media.find(saved)
            assert pos >= 0 and media.find(saved, pos + 1) == -1, pos
        # Change only a byte of the retained-only page, using the loop
        # device to keep Linux's view of the backing media coherent.
        offset = pos + 611
        original = saved[611:612]
        bad = bytes([original[0] ^ 128])
        with open(member, 'r+b', buffering=0) as f:
            assert os.pread(f.fileno(), 1, offset) == original
            assert os.pwrite(f.fileno(), bad, offset) == 1
            os.fsync(f.fileno())
        try:
            damage = scrub(False)
            before = member_io(member)
            with backing.open('rb') as f:
                damaged_digest = hashlib.file_digest(f, 'sha256').hexdigest()
            reply = sp.run([cli, 'snapshot', 'rollback', snap, *flags],
                           capture_output=True, text=True, timeout=30)
            after = member_io(member)
            print('DAMAGED-SCRUB', damage, flush=True)
            print('DAMAGED-ROLLBACK', reply.returncode, reply.stdout.strip(), reply.stderr.strip(),
                  'WRITE-BYTES', after['write_bytes'] - before['write_bytes'], flush=True)
            if control:
                assert reply.returncode == 0, reply

                def fails(dev):
                    with block.direct(dev, os.O_RDONLY) as fd, mmap.mmap(-1, PAGE) as page:
                        try:
                            os.preadv(fd, [page], 0)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        else:
                            raise AssertionError('read of damaged rollback unexpectedly succeeded')
                        assert os.preadv(fd, [page], VOLUME - PAGE) == PAGE and page[:] == guard

                attached('damaged-live', fails)
            else:
                assert reply.returncode != 0 and not reply.stdout, reply
                assert after['write_bytes'] == before['write_bytes'], (before, after)
                with backing.open('rb') as f:
                    assert hashlib.file_digest(f, 'sha256').hexdigest() == damaged_digest
                attached('predecessor', lambda disk: check_volume(disk, expected(live, guard)))
        finally:
            with open(member, 'r+b', buffering=0) as f:
                assert os.pread(f.fileno(), 1, offset) == bad
                assert os.pwrite(f.fileno(), original, offset) == 1
                os.fsync(f.fileno())
        scrub(True)
        if not control:
            command(cli, 'snapshot', 'rollback', snap, *flags)
        attached('restored', lambda disk: print('FRESH-RESTORED',
                 check_volume(disk, expected(saved, guard)), flush=True))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path, help='fresh, empty directory on the test VM')
    parser.add_argument('--control', action='store_true', help='expect the old incorrect success')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run without -O: assertions perform and verify block I/O')
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    assert not any(args.scratch.iterdir())
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.control)
