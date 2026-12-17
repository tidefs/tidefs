# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Refuse rollback or cloning of a damaged retained volume payload."""
import argparse
from contextlib import contextmanager, ExitStack
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import random
import runpy
import subprocess as sp
import time

from writes import PAGE, VOLUME, block, check_volume, command, expected, member_io, seed
from run import loop_device

fixture = runpy.run_path(str(Path(__file__).with_name('export-wake.py')))
carrier, export = fixture['carrier'], fixture['export']


@contextmanager
def mounted_owner(cli, pool, member, work, profile):
    point = work / 'mnt'
    point.mkdir(exist_ok=True)
    log = work / f'{profile}-{time.monotonic_ns()}.log'
    with log.open('xb') as stream:
        owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', member,
                          '--mountpoint', point, '--coherency', profile, '-o', 'noatime'],
                         stdin=sp.DEVNULL, stdout=stream, stderr=sp.STDOUT)
    try:
        def ready():
            assert owner.poll() is None, log.read_text()
            return sp.run(['mountpoint', '-q', point], timeout=5).returncode == 0
        block.wait_for(ready, log.read_text)
        yield point
        export(cli, pool)
        assert owner.wait(timeout=15) == 0, log.read_text()
    finally:
        if owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)
        if any(f' {point} ' in line for line in Path('/proc/self/mountinfo').read_text().splitlines()):
            command('umount', '--lazy', '--no-canonicalize', point)


@contextmanager
def live_owner(cli, pool, member, work, mode, label):
    with ExitStack() as stack:
        if mode == 'standalone':
            owner, _ = stack.enter_context(carrier(cli, f'{pool}/keep', member, work / f'{label}.log'))
            yield
            export(cli, pool)
            assert owner.wait(timeout=15) == 0
        elif mode != 'offline':
            point = stack.enter_context(mounted_owner(cli, pool, member, work, mode))
            guard = point / 'mounted-guard'
            if not guard.exists():
                with guard.open('xb') as out:
                    out.write(b'unchanged mounted namespace')
                    out.flush()
                    os.fsync(out.fileno())
                dirfd = os.open(point, os.O_DIRECTORY | os.O_RDONLY)
                try:
                    os.fsync(dirfd)
                finally:
                    os.close(dirfd)
            yield
            assert guard.read_bytes() == b'unchanged mounted namespace'
        else:
            yield


def run(cli, work, control, mode, operation):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    pool = 'trollback' + hashlib.sha256(os.fsencode(work)).hexdigest()[:10]
    target = f'{pool}/vol'
    snap = target + '@saved'
    destination = target if operation == 'rollback' else f'{pool}/copy'
    rng = random.Random(104)
    saved, live, guard = [rng.randbytes(PAGE) for _ in range(3)]
    backing = work / 'member.img'
    with loop_device(backing, settle=Path('/run/udev/control').is_socket()) as member:
        flags = ('--devices', member)
        command(cli, 'pool', 'create', pool, '--no-mount', *flags)
        command(cli, 'volume', 'create', target, '--size', str(VOLUME), *flags)
        if mode == 'standalone':
            command(cli, 'volume', 'create', f'{pool}/keep', '--size', str(VOLUME), *flags)
        mutation_flags = flags if mode == 'offline' else ()
        mutation = ('rollback', snap) if operation == 'rollback' else (
            'clone', 'create', destination, snap)

        def mutate():
            return sp.run([cli, 'snapshot', *mutation, *mutation_flags],
                          capture_output=True, text=True, timeout=30)

        def attached(label, action, name=target):
            log = work / f'{label}.log'
            with carrier(cli, name, member, log) as (owner, dev):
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
            with live_owner(cli, pool, member, work, mode, 'damaged-owner'):
                before = member_io(member)
                with backing.open('rb') as f:
                    damaged_digest = hashlib.file_digest(f, 'sha256').hexdigest()
                reply = mutate()
                after = member_io(member)
                print('DAMAGED-SCRUB', damage, flush=True)
                print('DAMAGED-' + operation.upper(), reply.returncode, reply.stdout.strip(), reply.stderr.strip(),
                      'WRITE-BYTES', after['write_bytes'] - before['write_bytes'], flush=True)
                if not control:
                    assert reply.returncode != 0 and not reply.stdout, reply
                    assert damage['scan_error'] in reply.stderr, reply
                    assert after['write_bytes'] == before['write_bytes'], (before, after)
                    with backing.open('rb') as f:
                        assert hashlib.file_digest(f, 'sha256').hexdigest() == damaged_digest
            if control:
                assert reply.returncode == 0, reply

                def fails(dev):
                    with block.direct(dev, os.O_RDONLY) as fd, mmap.mmap(-1, PAGE) as page:
                        try:
                            os.preadv(fd, [page], 0)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        else:
                            raise AssertionError('read of damaged retained payload unexpectedly succeeded')
                        assert os.preadv(fd, [page], VOLUME - PAGE) == PAGE and page[:] == guard

                attached('damaged-live', fails, destination)
            else:
                attached('predecessor', lambda disk: check_volume(disk, expected(live, guard)))
                if operation == 'clone':
                    command(cli, 'volume', 'get', target, 'space.capacity', *flags)
                    absent = sp.run([cli, 'volume', 'get', destination, 'space.capacity', *flags],
                                    capture_output=True, text=True, timeout=30)
                    assert absent.returncode != 0 and not absent.stdout, absent
                    assert 'not found' in absent.stderr.lower() or 'does not exist' in absent.stderr.lower(), absent
        finally:
            with open(member, 'r+b', buffering=0) as f:
                assert os.pread(f.fileno(), 1, offset) == bad
                assert os.pwrite(f.fileno(), original, offset) == 1
                os.fsync(f.fileno())
        scrub(True)
        if not control:
            with live_owner(cli, pool, member, work, mode, 'restored-owner'):
                reply = mutate()
                assert reply.returncode == 0, reply
                assert ('restored' if operation == 'rollback' else 'created') in reply.stdout.lower(), reply
        def recovered(disk):
            print('FRESH-RECOVERED', check_volume(disk, expected(saved, guard)), flush=True)
            if operation == 'clone':
                seed(disk, rng.randbytes(PAGE), guard)

        attached('recovered', recovered, destination)
        if operation == 'clone':
            attached('source', lambda disk: check_volume(disk, expected(live, guard)))
            scrub(True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path, help='fresh, empty directory on the test VM')
    parser.add_argument('--control', action='store_true', help='expect the old incorrect success')
    parser.add_argument('--mode', choices=('offline', 'strict', 'writeback', 'standalone'),
                        default='offline')
    parser.add_argument('--operation', choices=('rollback', 'clone'), default='rollback')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run without -O: assertions perform and verify block I/O')
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    assert not any(args.scratch.iterdir())
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.control, args.mode, args.operation)
