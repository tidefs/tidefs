# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Match one preseeded 4 KiB O_DIRECT overwrite and fsync at a time."""
import argparse
import contextlib
import hashlib
import importlib.util
import json
import math
import mmap
import os
from pathlib import Path
import random
import re
import signal
import subprocess
import statistics
import time

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('shared.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
block = fixture.block
command = fixture.command
PAGE = 4096
VOLUME = 8 << 20
ORDERS = (('zfs', 'named'), ('named', 'zfs'), ('zfs', 'named'), ('named', 'zfs'))


def expected(first, guard):
    image = bytearray(VOLUME)
    image[:PAGE] = first
    image[-PAGE:] = guard
    return image


def check_volume(dev, image):
    assert int(command('blockdev', '--getsize64', dev)) == VOLUME
    with block.direct(dev, os.O_RDONLY) as fd, mmap.mmap(-1, 128 << 10) as data:
        for at in range(0, VOLUME, len(data)):
            assert os.preadv(fd, [data], at) == len(data)
            assert data[:] == image[at:at + len(data)], (dev, at)
    return hashlib.sha256(image).hexdigest()


def seed(dev, first, guard):
    with block.direct(dev, os.O_RDWR) as fd, mmap.mmap(-1, PAGE) as page:
        for at, data in ((0, first), (VOLUME - PAGE, guard)):
            page[:] = data
            assert os.pwrite(fd, page, at) == PAGE
        os.fsync(fd)


def measure(dev, payloads):
    before = block.cpu()
    latencies = []
    with block.direct(dev, os.O_RDWR) as fd, mmap.mmap(-1, PAGE) as page:
        start = time.perf_counter_ns()
        for data in payloads:
            page[:] = data
            begin = time.perf_counter_ns()
            assert os.pwrite(fd, page, 0) == PAGE
            os.fsync(fd)
            latencies.append(time.perf_counter_ns() - begin)
        elapsed = time.perf_counter_ns() - start
    delta = [a - b for a, b in zip(block.cpu(), before)]
    return dict(ops=len(latencies), iops=len(latencies) * 1e9 / elapsed,
                p95_ms=sorted(latencies)[math.ceil(.95 * len(latencies)) - 1] / 1e6,
                steal_pct=100 * delta[7] / max(1, sum(delta)), latency_ns=latencies)


@contextlib.contextmanager
def named(cli, pool, member, work, profile):
    flags = ('--devices', member)
    command(cli, 'pool', 'create', pool, '--no-mount', *flags)
    command(cli, 'volume', 'create', f'{pool}/vol', '--size', str(VOLUME), *flags)
    baseline = tuple(Path('/sys/class/block').glob('ublkb*'))
    mount = work / 'mnt'
    mount.mkdir()

    @contextlib.contextmanager
    def attached(label):
        owner_log = work / f'named-{label}-owner.log'
        client_log = work / f'named-{label}-attach.log'
        with owner_log.open('xb') as log:
            owner = subprocess.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                                      mount, '--coherency', profile, *flags],
                                     stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        client = None
        try:
            def mounted():
                assert owner.poll() is None, owner_log.read_text()
                return any(l.split()[4] == str(mount) and ' - fuse ' in l
                           for l in Path('/proc/self/mountinfo').read_text().splitlines())

            block.wait_for(mounted, owner_log.read_text)
            with client_log.open('xb') as log:
                client = subprocess.Popen([cli, 'block', 'attach', f'{pool}/vol'],
                                          stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)

            def serving():
                assert owner.poll() is None and client.poll() is None, owner_log.read_text() + client_log.read_text()
                match = re.search(r'^tidefs ublk carrier: serving (/dev/ublkb\d+)$', owner_log.read_text(), re.M)
                return Path(match[1]) if match and Path(match[1]).is_block_device() else None

            dev = block.wait_for(serving, client_log.read_text)
            assert set(Path('/sys/class/block').glob('ublkb*')) == set(baseline) | {Path('/sys/class/block') / dev.name}
            assert Path(f'/proc/{owner.pid}/exe').resolve() == cli
            yield dev
            command(cli, 'volume', 'detach', f'{pool}/vol')
            assert client.wait(timeout=20) == 0, client_log.read_text()
            command(cli, 'pool', 'export', pool)
            assert owner.wait(timeout=20) == 0, owner_log.read_text()
            block.wait_for(lambda: set(Path('/sys/class/block').glob('ublkb*')) == set(baseline), owner_log.read_text)
        finally:
            if client is not None and client.poll() is None:
                client.send_signal(signal.SIGTERM)
                client.wait(timeout=10)
            if owner.poll() is None:
                owner.send_signal(signal.SIGTERM)
                owner.wait(timeout=10)
            if any(l.split()[4] == str(mount) for l in Path('/proc/self/mountinfo').read_text().splitlines()):
                command('umount', '--lazy', '--no-canonicalize', mount)

    yield attached
    assert set(baseline) == set(Path('/sys/class/block').glob('ublkb*'))


@contextlib.contextmanager
def zfs(pool, member, work, zvol_id):
    scan = work / 'zfs-scan'
    scan.mkdir()
    (scan / 'vdev').symlink_to(member)
    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
            '-O', 'mountpoint=none', pool, member)
    try:
        command('zfs', 'create', '-s', '-V', str(VOLUME), '-b', str(PAGE),
                '-o', 'compression=off', '-o', 'dedup=off', '-o', 'checksum=on',
                '-o', 'sync=standard', '-o', 'volmode=dev', f'{pool}/vol')
        settings = {'volsize': str(VOLUME), 'volblocksize': str(PAGE), 'compression': 'off',
                    'dedup': 'off', 'checksum': 'on', 'sync': 'standard', 'volmode': 'dev'}
        found = dict(line.split('\t') for line in command('zfs', 'get', '-Hp', '-o',
                     'property,value', ','.join(settings), f'{pool}/vol').splitlines())
        assert found == settings, found
        (work / 'zfs-properties.json').write_text(json.dumps(found) + '\n')
    finally:
        command('zpool', 'export', pool)

    @contextlib.contextmanager
    def attached(_label):
        command('zpool', 'import', '-N', '-o', 'cachefile=none', '-d', scan, pool)
        try:
            yield fixture.zvol_device(pool, 'vol', zvol_id)
        finally:
            command('zpool', 'export', pool)

    try:
        yield attached
    finally:
        command('zpool', 'import', '-N', '-o', 'cachefile=none', '-d', scan, pool)
        command('zpool', 'destroy', pool)


def run(args):
    work, cli = args.work.resolve(), args.cli.resolve(strict=True)
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert command('sha256sum', cli).split()[0] == args.sha256 and 'LD_PRELOAD' not in os.environ
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert 0 < args.samples <= 192
    names = hashlib.sha256(os.fsencode(work)).hexdigest()[:10]
    result = {}
    rand = random.Random(64)
    first, guard = rand.randbytes(PAGE), rand.randbytes(PAGE)
    payload = [rand.randbytes(PAGE) for _ in range(args.samples)]
    print(args.sha256, command('uname', '-r'), command('zfs', 'version'), sep='\n', flush=True)
    print(json.dumps(dict(profile=args.profile, request=PAGE, samples=args.samples,
                          volume=VOLUME, member=fixture.fixture.MEMBER, orders=ORDERS)))
    for i, order in enumerate(ORDERS, 1):
        for arm in order:
            test = work / f'{arm}-{i}'
            test.mkdir(mode=0o700)
            image = test / 'member.img'
            with fixture.fixture.loop_device(image, settle=False) as member:
                cmd = (named(cli, f'tfwrite{names}{i}', member, test, args.profile) if arm == 'named'
                       else zfs(f'zfwrite{names}{i}', member, test, args.zvol_id))
                with cmd as attached:
                    with attached('live') as dev:
                        seed(dev, first, guard)
                        check_volume(dev, expected(first, guard))
                        row = measure(dev, payload)
                        check_volume(dev, expected(payload[-1], guard))
                        old = (Path('/sys/class/block', dev.name, 'diskseq')).read_text()
                    with attached('reopen') as dev:
                        new = (Path('/sys/class/block', dev.name, 'diskseq')).read_text()
                        assert old != new, dev
                        row['cold_volume_sha256'] = check_volume(dev, expected(payload[-1], guard))
            image.unlink()
            row.update(arm=arm, trial=i)
            print(json.dumps(row), flush=True)
            result.setdefault(arm, []).append(row)
    for arm, runs in result.items():
        medians = {k: statistics.median(r[k] for r in runs) for k in ('iops', 'p95_ms', 'steal_pct')}
        span = {k: round(max(abs(r[k] / medians[k] - 1) for r in runs) * 100, 2)
                for k in ('iops', 'p95_ms')}
        print(json.dumps(dict(summary=arm, medians=medians, max_deviation_pct=span)), flush=True)


p = argparse.ArgumentParser(description=__doc__)
p.add_argument('cli', type=Path)
p.add_argument('sha256')
p.add_argument('work', type=Path)
p.add_argument('zvol_id', type=Path)
p.add_argument('profile', choices=('strict', 'writeback'))
p.add_argument('--samples', type=int, default=192)
args = p.parse_args()
os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
run(args)
