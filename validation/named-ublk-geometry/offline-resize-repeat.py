#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise administrative turnover and verify a fresh raw singleton attachment."""

import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time
from contextlib import contextmanager


LOW = 256 << 20
HIGH = LOW + 4096
DATA = 40 << 20
TRANSFER = 128 << 10


def run(*args, expected=0):
    p = sp.run(args, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p.stdout


def wait_for(child, log, check):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        assert child.poll() is None, log.read_text()
        if result := check():
            return result
        time.sleep(.025)
    raise AssertionError(log.read_text())


def stop(child):
    if child.poll() is None:
        child.kill()
        child.wait(timeout=15)


def volume_image(disk, *, write=False):
    fd = os.open(disk, (os.O_RDWR if write else os.O_RDONLY) | os.O_DIRECT)
    try:
        with mmap.mmap(-1, TRANSFER) as buf:
            limit = DATA if write else LOW
            for offset in range(0, limit, TRANSFER):
                content = hashlib.shake_256(str(offset).encode()).digest(TRANSFER)
                if offset >= DATA:
                    content = bytes(TRANSFER)
                if write:
                    buf[:] = content
                    assert os.pwrite(fd, buf, offset) == TRANSFER
                    if offset % (1 << 20) == 0:
                        os.fsync(fd)
                else:
                    assert os.preadv(fd, [buf], offset) == TRANSFER
                    assert buf[:] == content, offset
            if write:
                os.fsync(fd)
            elif int(run('blockdev', '--getsize64', disk)) == HIGH:
                assert os.preadv(fd, [memoryview(buf)[:4096]], LOW) == 4096
                assert not any(buf[:4096])
    finally:
        os.close(fd)


def overwrite_first_block(disk, content):
    fd = os.open(disk, os.O_RDWR | os.O_DIRECT)
    try:
        with mmap.mmap(-1, 4096) as page:
            page[:] = content
            assert os.pwrite(fd, page, 0) == len(page)
            os.fsync(fd)
    finally:
        os.close(fd)


def rotate_snapshots(cli, target, snapshot, rounds, devices=()):
    rotating = target + '@rotate'
    for step in range(rounds):
        if step % 128 == 0:
            refusal = sp.run([cli, 'snapshot', 'create', snapshot, *devices],
                             text=True, capture_output=True, timeout=30)
            assert refusal.returncode == 1 and 'already exists' in refusal.stderr, refusal
        for verb in ('create', 'destroy'):
            p = sp.run([cli, 'snapshot', verb, rotating, *devices], text=True,
                       capture_output=True, timeout=30)
            if p.returncode:
                failure = (step + 1, verb, p.stdout, p.stderr)
                print('stopped', failure, flush=True)
                return failure
        if (step + 1) % 128 == 0:
            print('snapshot cycles', step + 1, flush=True)
    return None


def case(candidate, control, work, profile, precondition, rounds, snapshot_turnover):
    member = work / 'member'
    with member.open('xb') as f:
        f.truncate(64 << 20)
    loop = run('losetup', '--find', '--show', member).strip()
    pool = 'offresize' + work.name.rsplit('.', 1)[-1].lower()
    target = f'{pool}/vol'
    snapshot = target + '@retained'
    release = target + '@release'
    guard_bytes = b'keep through exported resize retirement'

    def ctl(cli, *args, **kw):
        return run(cli, *args, **kw)

    def digest():
        with member.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').digest()

    def status(cli):
        for _ in range(80):
            p = sp.run([cli, 'pool', 'status', pool, '--json'], text=True,
                       capture_output=True, timeout=10)
            report = json.loads(p.stdout)
            if p.returncode == 0:
                return report
            assert report.get('kind') == 'owner_busy' and report.get('retryable'), report
            time.sleep(.025)
        raise AssertionError('live status remained busy')

    @contextmanager
    def owner(cli, label, *, read_only=False):
        mnt = work / label
        mnt.mkdir()
        log = work / (label + '.log')
        flags = ['--read-only'] if read_only else []
        with log.open('xb') as out:
            child = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', loop,
                              '--mountpoint', mnt, '--coherency', profile, *flags],
                             stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        try:
            wait_for(child, log, mnt.is_mount)
            yield mnt
            ctl(cli, 'pool', 'export', pool)
            assert child.wait(timeout=20) == 0, log.read_text()
        finally:
            stop(child)
            if sp.run(['findmnt', '-rn', '-M', mnt], stdout=sp.DEVNULL).returncode == 0:
                run('umount', '-l', mnt)

    @contextmanager
    def attach(cli, label):
        log = work / ('attach-' + label + '.log')
        with log.open('xb') as out:
            child = sp.Popen([cli, 'block', 'attach', target], stdin=sp.DEVNULL,
                             stdout=out, stderr=sp.STDOUT)

        def find_disk():
            for row in status(cli)['block_attachments']:
                if row['volume'] == 'vol' and row.get('device'):
                    disk = Path(row['device'])
                    if disk.is_block_device():
                        return disk
            return None

        try:
            disk = wait_for(child, log, find_disk)
            yield disk
            ctl(cli, 'volume', 'detach', target)
            assert child.wait(timeout=20) == 0 and not disk.exists(), log.read_text()
        finally:
            stop(child)

    try:
        run('udevadm', 'settle', '--timeout=10')
        assert run('losetup', '-n', '-O', 'BACK-FILE', loop).strip() == str(member)
        ctl(control, 'pool', 'create', pool, '--no-mount', '--zero', '--devices', loop)
        ctl(control, 'volume', 'create', target, '--size', str(LOW), '--devices', loop)
        last = LOW
        warm_cli = candidate if snapshot_turnover == 'mounted' else control
        with owner(warm_cli, 'warm') as mounted:
            guard = mounted / 'guard'
            with guard.open('xb') as f:
                f.write(guard_bytes)
                f.flush()
                os.fsync(f.fileno())
            directory = os.open(mounted, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
            with attach(warm_cli, 'warm') as disk:
                volume_image(disk, write=True)
            ctl(warm_cli, 'snapshot', 'create', snapshot)
            if snapshot_turnover == 'mounted':
                failure = rotate_snapshots(warm_cli, target, snapshot, rounds)
            elif snapshot_turnover in ('exported', 'exported-destroy'):
                if snapshot_turnover == 'exported-destroy':
                    with attach(warm_cli, 'release') as disk:
                        overwrite_first_block(disk, b'R' * 4096)
                    ctl(warm_cli, 'snapshot', 'create', release)
                    with attach(warm_cli, 'restore') as disk:
                        overwrite_first_block(disk, hashlib.shake_256(b'0').digest(4096))
                exhausted = rotate_snapshots(control, target, snapshot, precondition)
                assert exhausted is not None, 'control did not exhaust named history'
                _, verb, _, stderr = exhausted
                assert verb == 'create' and 'no space left on device' in stderr, exhausted
            for step in range(0 if snapshot_turnover else precondition):
                size = HIGH if step % 2 == 0 else LOW
                report = json.loads(ctl(control, 'volume', 'resize', target,
                                        '--size', str(size), '--json'))
                assert report['ok'] and report['size'] == size, report
                last = size
                if (step + 1) % 1000 == 0:
                    print('precondition', step + 1, flush=True)
        print('exported', last, digest().hex(), flush=True)

        if snapshot_turnover == 'exported-destroy':
            devices = ('--devices', loop)
            before = digest()
            refusal = sp.run([candidate, 'snapshot', 'destroy', target + '@missing', *devices],
                             text=True, capture_output=True, timeout=30)
            assert refusal.returncode == 1 and 'dataset not found in catalog' in refusal.stderr, refusal
            assert digest() == before, 'invalid exported snapshot deletion changed the member'
            report = json.loads(ctl(candidate, 'snapshot', 'scrub', release, '--json', *devices))
            assert report['pass'] and report['payloads'] > 0, report
            result = sp.run([candidate, 'snapshot', 'destroy', release, *devices],
                            text=True, capture_output=True, timeout=60)
            failure = None if result.returncode == 0 else result
            print('exported destroy', result.stdout, result.stderr, flush=True)
            if failure is None:
                assert 'logically destroyed' in result.stdout, result
                receipt = result.stdout.split(' candidates=', 1)[1].split()[0]
                assert int(receipt) > 0, result
        elif snapshot_turnover == 'exported':
            devices = ('--devices', loop)
            before = digest()
            refusal = sp.run([candidate, 'snapshot', 'create', snapshot, *devices],
                             text=True, capture_output=True, timeout=30)
            assert refusal.returncode == 1 and 'already exists' in refusal.stderr, refusal
            assert digest() == before, 'invalid exported snapshot creation changed the member'
            failure = rotate_snapshots(candidate, target, snapshot, rounds, devices)
        elif not snapshot_turnover:
            before = digest()
            refused = sp.run([candidate, 'volume', 'resize', target, '--size', str(last),
                              '--devices', loop, '--json'], text=True, capture_output=True, timeout=30)
            assert refused.returncode == 1, refused
            report = json.loads(refused.stdout)
            assert not report['ok'] and 'already matches' in report['error'], report
            assert digest() == before, 'invalid resize changed the member'

            failure = None
            started = time.monotonic()
            for step in range(rounds):
                size = HIGH if last == LOW else LOW
                p = sp.run([candidate, 'volume', 'resize', target, '--size', str(size),
                            '--devices', loop, '--json'], text=True, capture_output=True, timeout=60)
                if p.returncode != 0:
                    failure = (step, p.stdout, p.stderr)
                    print('stopped', failure, flush=True)
                    break
                report = json.loads(p.stdout)
                assert report['ok'] and report['size'] == size, report
                last = size
                if (step + 1) % 128 == 0:
                    print('offline', step + 1, round(time.monotonic() - started, 2), flush=True)

        before = digest()
        with owner(candidate, 'cold', read_only=True) as mounted:
            with attach(candidate, 'cold') as disk:
                assert int(run('blockdev', '--getsize64', disk)) == last
                volume_image(disk)
            assert (mounted / 'guard').read_bytes() == guard_bytes
            if snapshot_turnover:
                inventory = json.loads(ctl(candidate, 'snapshot', 'list', pool, '--json'))
                expected = ['vol@retained']
                if snapshot_turnover == 'exported-destroy' and failure is not None:
                    expected.append('vol@release')
                assert sorted(row['path'] for row in inventory['volume_snapshots']) == sorted(expected), inventory
            report = json.loads(ctl(candidate, 'snapshot', 'scrub', snapshot, '--json'))
            assert report['pass'] and report['payloads'] > 0, report
        assert digest() == before, 'read-only reopen changed the member'
        print('COLD-EXACT', last, before.hex(), flush=True)
        assert failure is None, failure
    finally:
        assert run('losetup', '-n', '-O', 'BACK-FILE', loop).strip() == str(member)
        run('losetup', '-d', loop)
        assert not run('losetup', '-j', member).strip()
    member.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('control', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('profile', choices=('strict', 'writeback'))
    snapshots = parser.add_mutually_exclusive_group()
    snapshots.add_argument('--mounted-snapshots', dest='snapshot_turnover',
                           action='store_const', const='mounted')
    snapshots.add_argument('--exported-snapshots', dest='snapshot_turnover',
                           action='store_const', const='exported')
    snapshots.add_argument('--exported-snapshot-destroy', dest='snapshot_turnover',
                           action='store_const', const='exported-destroy')
    parser.add_argument('--precondition', type=int, default=9000)
    parser.add_argument('--rounds', type=int, default=1024)
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and Path('/dev/fuse').is_char_device()
    os.umask(0o077)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '9a' * 32
    work = Path(tempfile.mkdtemp(prefix='offline-resize.', dir=args.scratch.resolve(strict=True)))
    print('case', work, flush=True)
    run('mount', '-t', 'tmpfs', '-o', 'size=8m,mode=700', 'tmpfs', '/run/tidefs')
    try:
        case(args.candidate.resolve(strict=True), args.control.resolve(strict=True), work,
             args.profile, args.precondition, args.rounds, args.snapshot_turnover)
    finally:
        run('umount', '/run/tidefs')
    print(f'{args.snapshot_turnover.upper()}-SNAPSHOT-PASS' if args.snapshot_turnover
          else 'OFFLINE-RESIZE-PASS', flush=True)


if __name__ == '__main__':
    main()
