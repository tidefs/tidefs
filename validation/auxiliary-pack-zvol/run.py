# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exact warm QD1 reads on existing local block carriers."""
import argparse
from collections import Counter
import contextlib
import hashlib
import json
import mmap
import os
from pathlib import Path
import random
import re
import signal
import statistics
import subprocess as sp
import time

BLOCK = 4096
# Each canonical volume chunk occupies one frame with a 64-byte header.
CHUNK = BLOCK - 64
SIZE = 512 * 1024
SAMPLES = 256
READ_SIZES = (4096, 131072)


def command(*args):
    return sp.check_output(args, text=True, timeout=60).strip()


def wait_for(predicate, detail):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.02)
    raise RuntimeError(detail())


def ublk_present():
    return any(Path('/sys/class/block').glob('ublkb*'))


@contextlib.contextmanager
def attach(args, log, packs=None):
    assert not ublk_present()
    if packs is not None:
        args = [*args, '--pack-copy-dir', packs, '--pack-bytes', '65536', '--pack-follow']
    with log.open('xb') as fd:
        child = sp.Popen(args, stdin=sp.DEVNULL, stdout=fd, stderr=sp.STDOUT)
    try:
        def serving():
            if child.poll() is not None:
                raise RuntimeError(log.read_text())
            match = re.search(r'^tidefs ublk carrier: serving (/dev/ublkb\d+)$', log.read_text(), re.M)
            return Path(match[1]) if match and Path(match[1]).is_block_device() else None

        yield wait_for(serving, log.read_text), child.pid
        child.send_signal(signal.SIGTERM)
        assert child.wait(timeout=30) == 0, log.read_text()
        wait_for(lambda: not ublk_present(), log.read_text)
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=10)


@contextlib.contextmanager
def direct(disk, access):
    fd = os.open(disk, os.O_DIRECT | os.O_CLOEXEC | access)
    try:
        yield fd
    finally:
        os.close(fd)


def seed(disk, data):
    with direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, 131072) as page:
        for at in range(0, len(data), len(page)):
            page[:] = data[at:at + len(page)]
            assert os.pwritev(fd, [page], at) == len(page)
        os.fsync(fd)


def cpu():
    return tuple(map(int, Path('/proc/stat').read_text().splitlines()[0].split()[1:9]))


def frame_reads(size, offsets):
    return sum((at + size - 1) // CHUNK - at // CHUNK + 1 for at in offsets)


def measure(disk, data, size, offsets):
    with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as page:
        def read(at):
            start = time.monotonic_ns()
            count = os.preadv(fd, [page], at)
            ns = time.monotonic_ns() - start
            assert count == size and page[:] == data[at:at + size], (disk, at, size, count)
            return ns

        for at in range(0, len(data), size):
            read(at)
        before = cpu()
        start = time.monotonic_ns()
        ns = [read(at) for at in offsets]
        elapsed = time.monotonic_ns() - start
        delta = [a - b for a, b in zip(cpu(), before)]
        ns.sort()
        return {'iops': len(ns) * 1e9 / elapsed,
                'p95_ms': ns[(len(ns) * 95 + 99) // 100 - 1] / 1e6,
                'steal_pct': 100 * delta[7] / max(1, sum(delta)), 'exact': len(ns)}


def fixture(cli, work):
    member = work / 'member'
    packs = work / 'packs'
    packs.mkdir(mode=0o700)
    pool, volume = '07' * 16, '04' * 16
    target = f'{pool}/{volume}'
    common = ['--canonical-member', '08' * 16, '--devices', member]
    command(cli, 'pool', 'create', pool, '--file-devices', '--member-bytes', '33554432', *common)
    floor = json.loads(command(cli, 'volume', 'create', target, '--size', str(SIZE), '--json', *common))['generation']
    args = [cli, 'block', 'attach', target, '--minimum-generation', str(floor), '--queue-depth', '8', *common]
    data = random.Random(20261209).randbytes(SIZE)
    with attach(args, work / 'seed.log') as (disk, _):
        seed(disk, data)
    return member, packs, args, data


def wait_for_packs(packs, log):
    wait_for(lambda: sum(p.stat().st_size // BLOCK - 1 for p in packs.glob('*.tpack'))
             == (SIZE + CHUNK - 1) // CHUNK, log.read_text)
    # Names precede verified readback. A later check of the carrier's hit
    # count is required, not just this wait.
    time.sleep(0.5)


def compare(cli, work):
    _, packs, args, data = fixture(cli, work)
    rng = random.Random(301)
    offsets = {size: [rng.randrange(0, SIZE, size) for _ in range(SAMPLES)] for size in READ_SIZES}

    image = work / 'vdev.img'
    with image.open('xb') as fd:
        fd.truncate(128 << 20)
    loop = command('losetup', '--find', '--show', image)
    name = 'tidefs_pack_' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    active = False
    try:
        command('zpool', 'create', '-o', 'ashift=12', '-O', 'mountpoint=none', name, loop)
        active = True
        command('zfs', 'create', '-V', str(SIZE), '-b', '4096', '-o', 'compression=off',
                '-o', 'primarycache=all', '-o', 'sync=standard', f'{name}/read')
        zvol = Path('/dev/zvol', name, 'read')
        wait_for(zvol.is_block_device, lambda: f'no zvol device at {zvol}')
        seed(zvol, data)
        command('zpool', 'sync', name)

        results = {}
        orders = (('zvol', 'member', 'pack'), ('pack', 'zvol', 'member'), ('member', 'pack', 'zvol'))
        for trial, order in enumerate(orders, 1):
            for arm in order:
                log = work / f'{arm}-{trial}.log'
                dest = packs if arm == 'pack' else None
                device = contextlib.nullcontext((zvol, None)) if arm == 'zvol' else attach(args, log, dest)
                with device as (disk, _):
                    if dest is not None:
                        wait_for_packs(packs, log)
                    for size in READ_SIZES:
                        result = measure(disk, data, size, offsets[size])
                        print(json.dumps(dict(result, arm=arm, trial=trial, size=size)), flush=True)
                        results.setdefault((arm, size), []).append(result)
                if dest is not None:
                    report = log.read_text()
                    hits = sum(frame_reads(size, range(0, SIZE, size)) + frame_reads(size, offsets[size])
                               for size in READ_SIZES)
                    match = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 ', report, re.M)
                    # The kernel can split a read inside a canonical chunk,
                    # causing an extra hit but not removing a required hit.
                    assert match and int(match[1]) >= hits and ' error=None' in report, report
                    print(f'pack trial {trial}: {match[1]} hits (at least {hits} required), zero fallbacks', flush=True)
                    assert not list(packs.iterdir()), report
        for arm in ('zvol', 'member', 'pack'):
            for size in READ_SIZES:
                trials = results[arm, size]
                print(arm, size, 'median', {k: statistics.median(t[k] for t in trials)
                                             for k in ('iops', 'p95_ms', 'steal_pct')}, flush=True)
    finally:
        if active:
            command('zpool', 'export', name)
        command('losetup', '--detach', loop)


@contextlib.contextmanager
def trace_reads(pid, trace, log):
    with log.open('xb') as fd:
        tracer = sp.Popen(['strace', '-f', '-qq', '-ttt', '-yy', '-s', '0', '-e', 'trace=pread64',
                           '-o', trace, '-p', str(pid)], stdout=fd, stderr=sp.STDOUT)
    try:
        def all_traced():
            if tracer.poll() is not None:
                raise RuntimeError(log.read_text())
            tasks = list(Path(f'/proc/{pid}/task').glob('*/status'))
            return bool(tasks) and all(f'TracerPid:\t{tracer.pid}\n' in p.read_text() for p in tasks)

        wait_for(all_traced, log.read_text)
        yield
    finally:
        if tracer.poll() is None:
            tracer.send_signal(signal.SIGINT)
        assert tracer.wait(timeout=10) == 0, log.read_text()


PREAD = re.compile(r'^\s*\d+\s+(\d+\.\d+) pread64\(\d+<([^>]+)>, .*?, (\d+), (\d+)\)\s+= (\d+)$')


def backing_counts(member, packs, trace, intervals):
    label_bytes = 1 << 20
    backup = member.stat().st_size - label_bytes
    # Canonical redo layout: three header sectors, 51 sectors apart.
    roots = {(3 + 51 * slot) * BLOCK + base for slot in range(3) for base in (0, backup)}
    results = [Counter() for _ in intervals]
    for line in trace.read_text().splitlines():
        match = PREAD.fullmatch(line)
        if not match:
            raise RuntimeError(f'unparsed in-flight read: {line}')
        time_s, path, requested, offset, result = match.groups()
        seconds, fraction = time_s.split('.')
        stamp = int(seconds) * 10**9 + int(fraction.ljust(9, '0'))
        at = int(offset)
        file = Path(path)
        for counts, (start, end) in zip(results, intervals):
            if not start <= stamp <= end:
                continue
            assert requested == result == str(BLOCK), line
            if file == member:
                if at in roots:
                    counts['root'] += 1
                else:
                    assert label_bytes <= at < backup, line
                    counts['arena'] += 1
            elif file.parent == packs and file.suffix == '.tpack':
                counts['pack_body' if at else 'pack_header'] += 1
            else:
                raise RuntimeError(f'unclassified backing read: {line}')
            break
    return results


def profile(cli, work):
    member, packs, args, data = fixture(cli, work)
    expected = {}
    for tag in ('member', 'pack'):
        log, trace = work / f'{tag}.log', work / f'{tag}.trace'
        dest = packs if tag == 'pack' else None
        requests = [(size, at) for size in READ_SIZES for at in (0, size, size * 2)]
        intervals = []
        with attach(args, log, dest) as (disk, pid):
            if dest is not None:
                wait_for_packs(packs, log)
            with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, max(READ_SIZES)) as page:
                for size, at in requests:
                    with memoryview(page)[:size] as buf:
                        assert os.preadv(fd, [buf], at) == size and buf == data[at:at + size]
                with trace_reads(pid, trace, work / f'{tag}-strace.log'):
                    for size, at in requests:
                        with memoryview(page)[:size] as buf:
                            start = time.time_ns()
                            assert os.preadv(fd, [buf], at) == size
                            intervals.append((start, time.time_ns()))
                            assert buf == data[at:at + size]
        if dest:
            hits = 2 * sum(frame_reads(size, [at]) for size, at in requests)
            assert f'auxiliary pack reads={hits} fallbacks=0 ' in log.read_text(), log.read_text()
        for (size, at), counts in zip(requests, backing_counts(member, packs, trace, intervals)):
            frames = frame_reads(size, [at])
            assert counts['root'] == 6 and counts['arena'] > 0, counts
            if dest:
                assert counts['pack_header'] > 0 and counts['pack_body'] == frames, counts
                assert counts['arena'] + frames == expected[size, at], counts
            else:
                assert counts['pack_header'] == counts['pack_body'] == 0, counts
                expected[size, at] = counts['arena']
            print(json.dumps(dict(counts, arm=tag, offset=at, size=size)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--trace-reads', action='store_true', help='count only member and pack preads; no timing')
    opts = parser.parse_args()
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not ublk_present()
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    store = os.statvfs(work.parent)
    assert store.f_bavail * store.f_frsize >= 512 << 20
    assert command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, command('uname', '-r'), flush=True)
    if opts.trace_reads:
        profile(cli, work)
    else:
        print(command('zfs', 'version'), flush=True)
        compare(cli, work)
    assert not ublk_present()
