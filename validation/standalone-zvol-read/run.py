# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Sustained warm exact reads through a standalone named volume and a zvol."""
import argparse
from collections import Counter
import contextlib
import errno
import hashlib
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
import re
import statistics
import struct
import time

# Reuse the same direct I/O, safe attachment cleanup, and latency boundaries
# as the canonical pack comparison. Only the setup and workload differ.
spec = importlib.util.spec_from_file_location(
    'block_fixture', Path(__file__).resolve().parents[1] / 'auxiliary-pack-zvol' / 'run.py')
block = importlib.util.module_from_spec(spec)
spec.loader.exec_module(block)

PAYLOAD = 512 << 10
VOLUME = 64 << 20
MEMBER = 256 << 20
REQUEST = 4096
SAMPLES = 65536
ORDERS = (('zvol', 'named'), ('named', 'zvol'), ('zvol', 'named'))
# strace -yy adds a block major:minor annotation inside the fd's path.
BLOCK_PREAD = re.compile(r'^pread64\(\d+<([^<>]+)<block \d+:\d+>>, .*?, (\d+), (\d+)\)\s+= (\d+)$')


def command(*args):
    return block.command(*args)


@contextlib.contextmanager
def loop_device(path):
    with path.open('xb') as f:
        f.truncate(MEMBER)
    device = command('losetup', '--find', '--show', path)
    try:
        command('udevadm', 'settle', '--timeout=10')
        yield device
    finally:
        command('losetup', '--detach', device)
        # Detach may defer release while a closing consumer still has a pin.
        block.wait_for(lambda: not command('losetup', '-j', path),
                       lambda: f'loop still attached to {path}')


def zvol_wait(name):
    path = Path('/dev/zvol', name, 'read')
    return block.wait_for(lambda: path if path.is_block_device() else None,
                          lambda: f'no zvol device at {path}')


@contextlib.contextmanager
def reopened_zvol(name, scan):
    command('zpool', 'import', '-N', '-o', 'cachefile=none', '-d', scan, name)
    try:
        yield zvol_wait(name)
    finally:
        command('zpool', 'export', name)


def loop_reads(device):
    stats = Path('/sys/class/block', Path(device).name, 'stat').read_text().split()
    return int(stats[0]), 512 * int(stats[2])


def summaries(rows):
    for arm, runs in rows.items():
        medians = {k: statistics.median(r[k] for r in runs)
                   for k in ('iops', 'p95_ms', 'steal_pct')}
        spread = {k: max(abs(r[k] / medians[k] - 1) for r in runs) * 100
                  for k in ('iops', 'p95_ms')}
        print(json.dumps(dict(arm=arm, median=medians, max_deviation_pct=spread)), flush=True)
        yield arm, medians, spread


def trace_reads(attach, device, work, data, probe):
    trace = work / 'named.trace'
    alloc_log = work / 'named.allocs'
    inject = ('-E', f'LD_PRELOAD={probe}', '-E', f'TIDEFS_FRAME_ALLOC_LOG={alloc_log}') if probe else None
    intervals = []
    with block.attach(attach, work / 'named-trace.log', trace=trace, short_root=inject) as disk, \
            block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, REQUEST) as page:
        for at in (0, REQUEST, 15 * REQUEST, 16 * REQUEST, PAYLOAD - REQUEST):
            start = time.time_ns()
            got = os.preadv(fd, [page], at)
            end = time.time_ns()
            assert got == REQUEST and page[:] == data[at:at + REQUEST], (at, got)
            intervals.append((at, start, end))

    counts = {at: Counter() for at, _, _ in intervals}
    first_tail = []
    for line in trace.read_text().splitlines():
        event = block.TRACE_EVENT.fullmatch(line)
        assert event, line
        seconds, fraction, syscall = event.groups()
        stamp = int(seconds) * 10**9 + int(fraction.ljust(9, '0'))
        for at, start, end in intervals:
            if not start <= stamp <= end:
                continue
            match = BLOCK_PREAD.fullmatch(syscall) or block.PREAD.fullmatch(syscall)
            assert match, line
            path, requested, offset, received = match.groups()
            if path == device:
                assert requested == received, line
                counts[at][int(received)] += 1
                if at == 0 and int(received) == (64 << 10) + 128:
                    first_tail.append(int(offset))
    stamps = [stamp for (stamp,) in struct.iter_unpack('=Q', alloc_log.read_bytes())] if probe else []
    if probe:
        assert len(first_tail) == 1, first_tail
        check_damage(attach, device, work, data, first_tail[0])
    for at, counter in counts.items():
        assert counter, (device, at, trace)
        allocation = {}
        if probe:
            start, end = next((start, end) for off, start, end in intervals if off == at)
            allocation['alloc_65536'] = sum(start <= stamp <= end for stamp in stamps)
        print(json.dumps(dict(offset=at, member_calls=sum(counter.values()),
                              member_bytes=sum(n * count for n, count in counter.items()),
                              read_sizes=counter, **allocation)), flush=True)


def check_damage(attach, device, work, data, payload_at):
    # Damage a byte in the selected allocation but outside the first reply.
    at = payload_at + 2 * REQUEST
    with block.attach(attach, work / 'named-damage.log') as disk, \
            Path(device).open('r+b', buffering=0) as backing, \
            block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, REQUEST) as page:
        assert os.preadv(fd, [page], 0) == REQUEST and page[:] == data[:REQUEST]
        assert os.pread(backing.fileno(), 64, payload_at) == data[:64]
        before = os.pread(backing.fileno(), 1, at)
        assert before == data[2 * REQUEST:2 * REQUEST + 1]
        try:
            assert os.pwrite(backing.fileno(), bytes([before[0] ^ 1]), at) == 1
            os.fsync(backing.fileno())
            page[:] = bytes([0xA7]) * REQUEST
            try:
                os.preadv(fd, [page], 0)
            except OSError as error:
                assert error.errno in (errno.EIO, errno.EINVAL), error
            else:
                raise AssertionError('damaged allocation returned a block')
            assert page[:] == bytes([0xA7]) * REQUEST
        finally:
            assert os.pwrite(backing.fileno(), before, at) == 1
            os.fsync(backing.fileno())
        assert os.preadv(fd, [page], 0) == REQUEST and page[:] == data[:REQUEST]
    with block.attach(attach, work / 'named-restored.log') as disk, \
            block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, len(data)) as page:
        assert os.preadv(fd, [page], 0) == len(data) and page[:] == data
    print('PASS: damage outside the reply refused; restored allocation and fresh reopen exact', flush=True)


def run(cli, work, trace, probe):
    name = hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    pool = f'tfsnamed{name}'
    zpool = f'tfsref{name}'
    target = f'{pool}/read'
    data = random.Random(20261210).randbytes(PAYLOAD)
    rng = random.Random(301)
    offsets = [rng.randrange(0, PAYLOAD, REQUEST) for _ in range(SAMPLES)]
    print(json.dumps(dict(working_bytes=PAYLOAD, volume_bytes=VOLUME, loop_bytes=MEMBER,
                          samples=SAMPLES, request=REQUEST, order=ORDERS,
                          payload_sha256=hashlib.sha256(data).hexdigest())), flush=True)
    with loop_device(work / 'named.img') as named, loop_device(work / 'zvol.img') as ref:
        command(cli, 'pool', 'create', pool, '--no-mount', '--devices', named)
        command(cli, 'volume', 'create', target, '--size', str(VOLUME), '--devices', named)
        attach = [cli, 'block', 'attach', target, '--devices', named, '--queue-depth', '8']
        with block.attach(attach, work / 'named-seed.log') as disk:
            block.seed(disk, data)

        if trace:
            trace_reads(attach, named, work, data, probe)
            return True

        scan = work / 'zvol-import'
        scan.mkdir()
        (scan / 'vdev').symlink_to(ref)
        command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
                '-O', 'mountpoint=none', zpool, ref)
        try:
            vol = f'{zpool}/read'
            command('zfs', 'create', '-V', str(VOLUME), '-b', str(REQUEST),
                    '-o', 'checksum=on', '-o', 'compression=off', '-o', 'primarycache=all',
                    '-o', 'sync=standard', vol)
            block.seed(zvol_wait(zpool), data)
            command('zpool', 'sync', zpool)
            print(command('zfs', 'get', '-H', 'volsize,volblocksize,checksum,compression,primarycache,sync', vol),
                  flush=True)
        finally:
            command('zpool', 'export', zpool)

        results = {'zvol': [], 'named': []}
        for trial, order in enumerate(ORDERS, 1):
            for arm in order:
                device = ref if arm == 'zvol' else named
                carrier = (reopened_zvol(zpool, scan) if arm == 'zvol' else
                           block.attach(attach, work / f'named-{trial}.log'))
                with carrier as disk:
                    before = loop_reads(device)
                    result = block.measure(disk, data, REQUEST, offsets)
                    after = loop_reads(device)
                result['loop_reads_including_warmup'] = after[0] - before[0]
                result['loop_read_bytes_including_warmup'] = after[1] - before[1]
                results[arm].append(result)
                print(json.dumps(dict(result, arm=arm, trial=trial)), flush=True)

    report = {arm: (median, spread) for arm, median, spread in summaries(results)}
    z, z_spread = report['zvol']
    t, t_spread = report['named']
    iops_ratio = t['iops'] / z['iops']
    p95_ratio = t['p95_ms'] / z['p95_ms']
    stable = max(*z_spread.values(), *t_spread.values()) <= 5
    qualified = (stable and iops_ratio >= 1 - z_spread['iops'] / 100
                 and p95_ratio <= 1 + z_spread['p95_ms'] / 100)
    print(json.dumps(dict(stable=stable, matched_warm_target=qualified,
                          named_over_zvol_iops=iops_ratio, named_over_zvol_p95=p95_ratio)), flush=True)
    return qualified


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--trace-named', action='store_true',
                        help='count exact member preads in a separate run, without timing')
    parser.add_argument('--allocation-probe', type=Path,
                        help='count 65536-byte allocations and check corrupt allocation refusal')
    opts = parser.parse_args()
    if opts.allocation_probe and not opts.trace_named:
        parser.error('--allocation-probe requires --trace-named')
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and not block.ublk_present()
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    stat = os.statvfs(work.parent)
    assert stat.f_bavail * stat.f_frsize >= 2 * MEMBER
    assert command('sha256sum', cli).split()[0] == opts.sha256
    work.mkdir(mode=0o700)
    print(opts.sha256, command('uname', '-r'), command('zfs', 'version'), sep='\n', flush=True)
    assert 'LD_PRELOAD' not in os.environ
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    probe = opts.allocation_probe.resolve(strict=True) if opts.allocation_probe else None
    qualified = run(cli, work, opts.trace_named, probe)
    assert not block.ublk_present()
    for image in work.glob('*.img'):
        assert not command('losetup', '-j', image)
    return 0 if qualified else 1


if __name__ == '__main__':
    raise SystemExit(main())
