#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Repeat exact live resizes past the old raw history limit, then cold-open."""

import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import signal
import subprocess as sp
import tempfile
import time
from contextlib import contextmanager


LOW = 256 << 20
HIGH = LOW + 4096
DATA = 40 << 20
TRANSFER = 128 << 10
ROUNDS = 12_000


def run(*args, expected=0):
    p = sp.run(args, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p.stdout


def wait_for(child, log, check):
    end = time.monotonic() + 15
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
    mode = os.O_RDWR if write else os.O_RDONLY
    fd = os.open(disk, mode | os.O_DIRECT)
    try:
        with mmap.mmap(-1, TRANSFER) as buf:
            limit = DATA if write else LOW
            for off in range(0, limit, TRANSFER):
                mapped = off < DATA
                content = hashlib.shake_256(str(off).encode()).digest(TRANSFER) if mapped else bytes(TRANSFER)
                if write:
                    buf[:] = content
                    assert os.pwrite(fd, buf, off) == TRANSFER
                    if off % (1 << 20) == 0:
                        os.fsync(fd)
                else:
                    assert os.preadv(fd, [buf], off) == TRANSFER and buf[:] == content, off
            if write:
                os.fsync(fd)
            elif int(run('blockdev', '--getsize64', disk)) == HIGH:
                assert os.preadv(fd, [memoryview(buf)[:4096]], LOW) == 4096 and not any(buf[:4096])
    finally:
        os.close(fd)


def case(cli, work, profile, retained):
    member = work / 'member'
    with member.open('xb') as f:
        f.truncate(64 << 20)
    loop = run('losetup', '--find', '--show', member).strip()
    pool = 'resize' + work.name.rsplit('.', 1)[-1].lower()
    target = f'{pool}/vol'
    snapshot = target + '@retained'

    def ctl(*args, **kw):
        return run(cli, *args, **kw)

    def digest():
        with member.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').digest()

    def status():
        for _ in range(40):
            p = sp.run([cli, 'pool', 'status', pool, '--json'], text=True, capture_output=True, timeout=10)
            report = json.loads(p.stdout)
            if p.returncode == 0:
                return report
            assert report.get('kind') == 'owner_busy' and report.get('retryable'), report
            time.sleep(.025)
        raise AssertionError('live status remained busy')

    @contextmanager
    def owner(label, *, cold=False):
        mnt = work / label
        mnt.mkdir()
        log = work / (label + '.log')
        with log.open('xb') as out:
            flags = ['--read-only'] if cold else []
            child = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', loop,
                             '--mountpoint', mnt, '--coherency', profile, *flags],
                            stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        try:
            wait_for(child, log, mnt.is_mount)
            yield mnt
            if cold:
                ctl('pool', 'export', pool)
                assert child.wait(timeout=15) == 0, log.read_text()
            else:
                child.kill()
                assert child.wait(timeout=15) == -signal.SIGKILL, log.read_text()
        finally:
            stop(child)
            # After owner loss, stat of the disconnected FUSE mount can fail.
            if sp.run(['findmnt', '-rn', '-M', mnt], stdout=sp.DEVNULL).returncode == 0:
                run('umount', '-l', mnt)

    @contextmanager
    def attach(label):
        log = work / ('attach-' + label + '.log')
        with log.open('xb') as out:
            child = sp.Popen([cli, 'block', 'attach', target], stdin=sp.DEVNULL,
                            stdout=out, stderr=sp.STDOUT)

        def find_disk():
            listing = status()
            for row in listing['block_attachments']:
                if row['volume'] == 'vol' and row.get('device'):
                    disk = Path(row['device'])
                    if disk.is_block_device():
                        return disk
            return None

        try:
            disk = wait_for(child, log, find_disk)
            yield disk
            ctl('volume', 'detach', target)
            assert child.wait(timeout=15) == 0 and not disk.exists(), log.read_text()
        finally:
            stop(child)

    try:
        run('udevadm', 'settle', '--timeout=10')
        assert run('losetup', '-n', '-O', 'BACK-FILE', loop).strip() == str(member)
        ctl('pool', 'create', pool, '--no-mount', '--zero', '--devices', loop)
        ctl('volume', 'create', target, '--size', str(LOW), '--devices', loop)
        refusal = None
        last = LOW
        with owner('live') as mounted:
            if retained:
                guard = mounted / 'guard'
                with guard.open('xb') as f:
                    f.write(b'keep through resize')
                    f.flush()
                    os.fsync(f.fileno())
                fd = os.open(mounted, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
            with attach('live') as disk:
                live_seq = (Path('/sys/class/block') / disk.name / 'diskseq').read_text()
                volume_image(disk, write=True)
            if retained:
                ctl('snapshot', 'create', snapshot)
            print('before', status()['physical_capacity'], flush=True)
            for step in range(ROUNDS):
                # Refuse at the normal work threshold as well as on a fresh
                # Pool; the new maintenance must not run for this request.
                if step == 900:
                    before = digest()
                    rc = json.loads(ctl('volume', 'resize', target, '--json', '--size', str(last), expected=1))
                    assert not rc['ok'] and 'already matches' in rc['error'], rc
                    assert digest() == before, 'same-size refusal changed the member'
                size = HIGH if step % 2 == 0 else LOW
                p = sp.run([cli, 'volume', 'resize', target, '--json', '--size', str(size)],
                           text=True, capture_output=True, timeout=30)
                if p.returncode != 0:
                    refusal = (step, p.stdout, p.stderr)
                    print('stopped', refusal, flush=True)
                    break
                result = json.loads(p.stdout)
                assert result['ok'] and result['size'] == size, result
                last = size
                if (step + 1) % 1000 == 0:
                    print(step + 1, status()['physical_capacity'], flush=True)
            print('after', status()['physical_capacity'], flush=True)
        before = digest()
        with owner('cold', cold=True) as mounted:
            with attach('cold') as disk:
                assert (Path('/sys/class/block') / disk.name / 'diskseq').read_text() != live_seq
                assert int(run('blockdev', '--getsize64', disk)) == last
                volume_image(disk)
            if retained:
                assert (mounted / 'guard').read_bytes() == b'keep through resize'
                report = json.loads(ctl('snapshot', 'scrub', snapshot, '--json'))
                assert report['pass'] and report['payloads'] > 0, report
        assert digest() == before, 'read-only reopen changed the member'
        print('COLD-EXACT', last, flush=True)
        assert refusal is None, refusal
    finally:
        assert run('losetup', '-n', '-O', 'BACK-FILE', loop).strip() == str(member)
        run('losetup', '-d', loop)
        assert not run('losetup', '-j', member).strip()
    member.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('profile', choices=('strict', 'writeback'))
    parser.add_argument('--retained', action='store_true')
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and Path('/dev/fuse').is_char_device()
    os.umask(0o077)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '9a' * 32
    work = Path(tempfile.mkdtemp(prefix='resize-repeat.', dir=args.scratch.resolve(strict=True)))
    print('case', work, flush=True)
    run('mount', '-t', 'tmpfs', '-o', 'size=8m,mode=700', 'tmpfs', '/run/tidefs')
    try:
        case(args.cli.resolve(strict=True), work, args.profile, args.retained)
    finally:
        run('umount', '/run/tidefs')
    print('RESIZE-REPEAT-PASS', flush=True)


if __name__ == '__main__':
    main()
