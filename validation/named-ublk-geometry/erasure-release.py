# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check exact retirement through a mounted 2+1 operator volume destroy."""
from contextlib import contextmanager, ExitStack
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import secrets
import struct
import subprocess as sp
import sys
import time

work, cli = map(Path, sys.argv[1:3])
profiles = sys.argv[3:]
assert profiles in (['strict'], ['writeback'])
profile = profiles[0]
pool = 'release' + secrets.token_hex(4)
mount = work / 'mnt'
mount.mkdir()
unit = 64 << 10
size = 2 << 20
grant_size = 4 << 20
paths = [work / f'member-{n}.img' for n in range(3)]


def run(*args):
    return sp.check_output(args, timeout=30, text=True).strip()


def wait_for(probe, reason):
    until = time.monotonic() + 15
    while time.monotonic() < until:
        result = probe()
        if result:
            return result
        time.sleep(.025)
    raise AssertionError(reason())


@contextmanager
def loop(path):
    with path.open('xb') as f:
        f.truncate(32 << 20)
    dev = run('losetup', '--find', '--show', path)
    try:
        yield dev
    finally:
        run('losetup', '-d', dev)
        wait_for(lambda: not run('losetup', '-j', path), lambda: f'{dev} still attached')
        path.unlink()


def status(*args):
    reply = sp.run([cli, 'pool', 'status', pool, *args, '--json'], text=True, capture_output=True, timeout=10)
    data = json.loads(reply.stdout)
    if reply.returncode == 1:
        assert data.get('kind') == 'owner_busy' and data.get('retryable'), reply
        return None
    reply.check_returncode()
    return data


@contextmanager
def owner(label, flags, *, crash=False):
    log = work / f'{label}.log'
    with log.open('xb') as f:
        proc = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', *loops,
                         '--mountpoint', mount, '--coherency', profile, *flags],
                        stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    try:
        def ready():
            assert proc.poll() is None, log.read_text()
            return mount.is_mount()
        wait_for(ready, log.read_text)
        yield
        if crash:
            proc.kill()
            assert proc.wait(15) == -9
        else:
            run('udevadm', 'settle', '--timeout=10')
            run(cli, 'pool', 'export', pool)
            assert proc.wait(15) == 0, log.read_text()
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(15)
        if sp.run(['findmnt', '-rn', '-M', mount], stdout=sp.DEVNULL).returncode == 0:
            run('umount', '-l', mount)


@contextmanager
def attach(label, dataset):
    log = work / f'{label}.log'
    before = {p.name for p in Path('/sys/class/block').glob('ublkb*')}
    target = f'{pool}/{dataset}'
    with log.open('xb') as f:
        proc = sp.Popen([cli, 'block', 'attach', target], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    try:
        def device():
            assert proc.poll() is None, log.read_text()
            data = status()
            if data is None:
                return None
            for row in data['block_attachments']:
                if row['volume'] == dataset and row['device']:
                    disk = Path(row['device'])
                    if disk.is_block_device():
                        assert disk.name not in before
                        return disk
            return None
        disk = wait_for(device, log.read_text)
        yield disk
        run(cli, 'volume', 'detach', target)
        assert proc.wait(15) == 0, log.read_text()
        wait_for(lambda: not (Path('/sys/class/block') / disk.name).exists(), log.read_text)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(15)


def payload(tag, offset):
    return hashlib.shake_256(f'{tag}:{offset}'.encode()).digest(unit)


def volume_io(disk, tag, count, *, write=False, start=0):
    fd = os.open(disk, os.O_DIRECT | (os.O_RDWR if write else os.O_RDONLY))
    try:
        with mmap.mmap(-1, unit) as view:
            for off in range(start, count, unit):
                expected = payload(tag, off)
                if write:
                    view[:] = expected
                    assert os.pwrite(fd, view, off) == unit
                else:
                    assert os.preadv(fd, [view], off) == unit
                    assert view[:] == expected, off
        if write:
            os.fsync(fd)
    finally:
        os.close(fd)


def counts():
    # The existing raw retirement record kind, not a logical delete marker.
    # Entropic shard data cannot plausibly contain this full 16-byte header
    # prefix. Independently confirm the expected zero body length and footer.
    retired = []
    for path in paths:
        raw = path.read_bytes()
        retired.append(sum(1 for m in re.finditer(rb'VLOSREC1\x03\x00\x03\x00\x60\x00\x00\x00', raw)
                           if struct.unpack_from('<Q', raw, m.start() + 24)[0] == 0
                           and raw[m.start() + 96:m.start() + 104] == b'VLOSEND2'))
    return retired


def digest():
    return [hashlib.sha256(path.read_bytes()).hexdigest() for path in paths]


def verify_grant():
    grant = mount / 'grant'
    assert (grant.stat().st_size, grant.stat().st_blocks) == (grant_size, grant_size // 512)
    assert grant.read_bytes() == bytes(grant_size)


with ExitStack() as stack:
    loops = [stack.enter_context(loop(p)) for p in paths]
    run('udevadm', 'settle', '--timeout=10')
    devices = ('--devices', *loops)
    run(cli, 'pool', 'create', pool, '--no-mount', '--zero', '--redundancy', 'erasure=2+1', *devices)
    for name in ('guard', 'victim'):
        run(cli, 'volume', 'create', f'{pool}/{name}', '--size', str(size), *devices)
    with owner('populate', []):
        with (mount / 'grant').open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, grant_size)
            os.fsync(f.fileno())
        fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        for name in ('guard', 'victim'):
            with attach('populate-' + name, name) as disk:
                volume_io(disk, name, size, write=True)
    run(cli, 'snapshot', 'create', f'{pool}/guard@retained', *devices)
    with owner('live', [], crash=True):
        verify_grant()
        with attach('live-guard', 'guard') as disk:
            seq = (Path('/sys/class/block') / disk.name / 'diskseq').read_text()
            before = counts()
            report = json.loads(run(cli, 'volume', 'destroy', f'{pool}/victim', '--json'))
            assert report['ok'] and report['destroyed_entries'] == 1, report
            reclaim = report['reclaim']
            assert reclaim['candidate_objects'] >= 32 and not reclaim['handoff_error'], reclaim
            debt = {'pending_plans': 0, 'pending_objects': 0}
            wait_for(lambda: (status() or {}).get('volume_reclaim') == debt, lambda: str(status()))
            after = counts()
            delta = [y - x for x, y in zip(before, after)]
            assert all(n >= 3 * reclaim['candidate_objects'] for n in delta), (before, after, reclaim)
            assert seq == (Path('/sys/class/block') / disk.name / 'diskseq').read_text()
            volume_io(disk, 'refill', unit, write=True)
            print('mounted exact retirements', profile, delta, 'release', reclaim, flush=True)
        verify_grant()
    exact = digest()
    with owner('cold', ['--read-only']):
        assert status()['volume_reclaim'] == debt
        verify_grant()
        with attach('cold-guard', 'guard') as disk:
            volume_io(disk, 'refill', unit)
            volume_io(disk, 'guard', size, start=unit)
        report = json.loads(run(cli, 'snapshot', 'scrub', f'{pool}/guard@retained', '--json'))
        assert report['pass'] and report['payloads'] >= 32, report
        print('cold exact', profile, size, 'retained scrub', report['payloads'], flush=True)
    assert digest() == exact
    print('MOUNTED-ERASURE-CURSOR-PASS', profile, flush=True)
