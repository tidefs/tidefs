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
# Only the first half of the 1 MiB leaf 0 is written. Leaf 1 is absent.
SPARSE_START = {'populated': 0, 'mapped-hole': PAYLOAD, 'absent-leaf': 2 * PAYLOAD}
SPARSE_ORDERS = (tuple(SPARSE_START), ('mapped-hole', 'absent-leaf', 'populated'),
                 ('absent-leaf', 'populated', 'mapped-hole'))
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


def member_reads(trace, device, intervals):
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
                yield at, int(received), int(offset)


def trace_reads(attach, device, work, data, probe, receipt_reads):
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
        if receipt_reads is not None:
            observations = list(member_reads(trace, device, intervals[:1]))
            receipt_at = allocation_receipt(device, observations)
            observed = sum(off <= receipt_at and receipt_at + 493 <= off + n
                           for _, n, off in observations)
            assert observed == receipt_reads, (observed, receipt_reads, receipt_at, observations)
            print(json.dumps(dict(allocation_receipt_reads=observed, allocation_receipt_at=receipt_at)), flush=True)
            check_receipt_damage(device, fd, page, data, receipt_at + 96)

    counts = {at: Counter() for at, _, _ in intervals}
    first_tail = []
    observations = list(member_reads(trace, device, intervals))
    for at, size, offset in observations:
        counts[at][size] += 1
        if at == 0 and size == (64 << 10) + 128:
            first_tail.append(offset)
        elif at == 0 and size == (64 << 10) + 224 + 493:
            first_tail.append(offset + 96)
    stamps = [stamp for (stamp,) in struct.iter_unpack('=Q', alloc_log.read_bytes())] if probe else []
    if probe or receipt_reads is not None:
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


def allocation_receipt(device, observations):
    tails = [off for _, size, off in observations if size == (64 << 10) + 128]
    pairs = [off for _, size, off in observations if size == (64 << 10) + 224 + 493]
    first_tail, = tails + [off + 96 for off in pairs]
    # The receipt matches the allocation's exact key, not its size or order.
    with Path(device).open('rb', buffering=0) as backing:
        header = os.pread(backing.fileno(), 96, first_tail - 96)
        assert header.startswith(b'VLOSREC1'), header[:8]
        key = header[56:88]
        offsets = {off for _, size, off in observations if 160 <= size <= 1024}
        offsets.update(off + (64 << 10) + 224 for off in pairs)
        receipts = []
        for off in offsets:
            wire = os.pread(backing.fileno(), 68, off + 96)
            if wire[:40] == b'TFSPRC3\0' + key:
                assert int.from_bytes(wire[60:68], 'little') == 64 << 10, wire
                receipts.append(off)
    receipt_at, = receipts
    return receipt_at


def check_receipt_damage(device, fd, page, data, at):
    with Path(device).open('r+b', buffering=0) as backing:
        before = os.pread(backing.fileno(), 8, at)
        assert before == b'TFSPRC3\0', before
        try:
            assert os.pwrite(backing.fileno(), b'!', at) == 1
            os.fsync(backing.fileno())
            page[:] = bytes([0xA7]) * REQUEST
            try:
                os.preadv(fd, [page], 0)
            except OSError as error:
                assert error.errno in (errno.EIO, errno.EINVAL), error
            else:
                raise AssertionError('damaged allocation receipt returned a block')
            assert page[:] == bytes([0xA7]) * REQUEST
        finally:
            assert os.pwrite(backing.fileno(), before, at) == len(before)
            os.fsync(backing.fileno())
        assert os.preadv(fd, [page], 0) == REQUEST and page[:] == data[:REQUEST]
    print('PASS: damaged allocation receipt was refused; restored bytes read on the same device', flush=True)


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


def sparse_trace(attach, device, work, data, receipt_reads):
    trace = work / 'sparse.trace'
    intervals, bad = [], []
    with block.attach(attach, work / 'sparse-trace.log', trace=trace) as disk, \
            block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, REQUEST) as page:
        for base in SPARSE_START.values():
            for step in (0, 15, 127):
                at = base + step * REQUEST
                start = time.time_ns()
                got = os.preadv(fd, [page], at)
                end = time.time_ns()
                if got != REQUEST or page[:] != data[at:at + REQUEST]:
                    bad.append((at, got))
                intervals.append((at, start, end))
    assert not bad, bad
    counts = {at: Counter() for at, _, _ in intervals}
    map_offsets = set()
    for at, size, offset in member_reads(trace, device, intervals):
        counts[at][size] += 1
        if size == 334:
            map_offsets.add(offset)
    expected = {
        'absent-leaf': Counter({493: 1, 334: 1}),
        'mapped-hole': Counter({493: 2, 334: 1, 842: 1}),
        'populated': Counter({493: 2 + receipt_reads, 334: 1, 842: 1, 96: 1, 65664: 1}),
    }
    for arm, base in SPARSE_START.items():
        observed = [count for at, count in counts.items() if base <= at < base + PAYLOAD]
        allowed = [expected[arm]]
        if arm == 'populated' and receipt_reads == 1:
            allowed.append(Counter({493: 2, 334: 1, 842: 1, 66253: 1}))
        assert len(observed) == 3 and observed[0] in allowed and all(row == observed[0] for row in observed), (arm, observed)
        counter = observed[0]
        print(json.dumps(dict(arm=arm, traced=len(observed), member_calls=sum(counter.values()),
                              member_bytes=sum(n * count for n, count in counter.items()),
                              read_sizes=counter)), flush=True)
    assert len(map_offsets) == 1, map_offsets
    check_map_damage(attach, device, work, data, map_offsets.pop() + 96)


def check_map_damage(attach, device, work, data, payload_at):
    # The sole child starts at byte 13. Damage its key, not the record header.
    at = payload_at + 14
    failed = []
    with block.attach(attach, work / 'sparse-map-damage.log') as disk, \
            Path(device).open('r+b', buffering=0) as backing, \
            block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, REQUEST) as page:
        assert os.pread(backing.fileno(), 8, payload_at) == b'TFSVMAP1'
        before = os.pread(backing.fileno(), 1, at)
        assert len(before) == 1
        try:
            assert os.pwrite(backing.fileno(), bytes([before[0] ^ 1]), at) == 1
            os.fsync(backing.fileno())
            for arm, base in SPARSE_START.items():
                sentinel = b'\xa7' * REQUEST
                page[:] = sentinel
                try:
                    os.preadv(fd, [page], base)
                except OSError as error:
                    if error.errno not in (errno.EIO, errno.EINVAL) or page[:] != sentinel:
                        failed.append((arm, error.errno))
                else:
                    failed.append((arm, 'returned a reply under a damaged map'))
        finally:
            assert os.pwrite(backing.fileno(), before, at) == 1
            os.fsync(backing.fileno())
        for arm, base in SPARSE_START.items():
            if os.preadv(fd, [page], base) != REQUEST or page[:] != data[base:base + REQUEST]:
                failed.append((arm, 'wrong reply after restoration'))
    assert not failed, failed
    print('PASS: all three regions refused the damaged map and read exactly after restoration', flush=True)


def sparse_control(cli, work, samples, only_trace, receipt_reads):
    pool = 'tfssparse' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    target = f'{pool}/read'
    seed = random.Random(20261210).randbytes(PAYLOAD)
    data = seed.ljust(SPARSE_START['absent-leaf'] + PAYLOAD, b'\0')
    rng = random.Random(301)
    offsets = [rng.randrange(0, PAYLOAD, REQUEST) for _ in range(samples)]
    with loop_device(work / 'named.img') as device:
        command(cli, 'pool', 'create', pool, '--no-mount', '--devices', device)
        command(cli, 'volume', 'create', target, '--size', str(VOLUME), '--devices', device)
        attach = [cli, 'block', 'attach', target, '--devices', device, '--queue-depth', '8']
        with block.attach(attach, work / 'seed.log') as disk:
            block.seed(disk, seed)
        if only_trace:
            sparse_trace(attach, device, work, data, receipt_reads)
            return True
        rows = {arm: [] for arm in SPARSE_START}
        for trial, order in enumerate(SPARSE_ORDERS, 1):
            for arm in order:
                base = SPARSE_START[arm]
                with block.attach(attach, work / f'{arm}-{trial}.log') as disk:
                    before = loop_reads(device)
                    result = block.measure(disk, data, REQUEST, [base + at for at in offsets],
                                           warm_offsets=range(base, base + PAYLOAD, REQUEST))
                    after = loop_reads(device)
                result['loop_reads_including_warmup'] = after[0] - before[0]
                rows[arm].append(result)
                print(json.dumps(dict(result, arm=arm, trial=trial)), flush=True)
        report = list(summaries(rows))
        stable = all(max(spread.values()) <= 5 for _, _, spread in report)
        print(json.dumps(dict(stable=stable)), flush=True)
        return stable


def run(cli, work, trace, probe, receipt_reads):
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
            trace_reads(attach, named, work, data, probe, receipt_reads)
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
    parser.add_argument('--allocation-receipt-reads', type=int, choices=(1, 2),
                        help='check the number of allocation receipt reads and test corruption refusal')
    parser.add_argument('--allocation-probe', type=Path,
                        help='count 65536-byte allocations and check corrupt allocation refusal')
    parser.add_argument('--sparse-control', action='store_true',
                        help='compare populated and sparse reads on the same TideFS volume')
    parser.add_argument('--sparse-samples', type=int, default=8192,
                        help='number of timed reads per sparse-control arm')
    opts = parser.parse_args()
    if opts.allocation_receipt_reads and not opts.trace_named:
        parser.error('--allocation-receipt-reads requires --trace-named')
    if opts.allocation_probe and not opts.trace_named:
        parser.error('--allocation-probe requires --trace-named')
    if opts.sparse_control and opts.allocation_probe:
        parser.error('--allocation-probe cannot be used with --sparse-control')
    if not 1 <= opts.sparse_samples <= SAMPLES:
        parser.error('--sparse-samples must be between 1 and 65536')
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
    print(opts.sha256, command('uname', '-r'), sep='\n', flush=True)
    if not opts.sparse_control:
        print(command('zfs', 'version'), flush=True)
    assert 'LD_PRELOAD' not in os.environ
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    probe = opts.allocation_probe.resolve(strict=True) if opts.allocation_probe else None
    if opts.sparse_control:
        qualified = sparse_control(cli, work, opts.sparse_samples, opts.trace_named,
                                   opts.allocation_receipt_reads or 1)
    else:
        qualified = run(cli, work, opts.trace_named, probe, opts.allocation_receipt_reads)
    assert not block.ublk_present()
    for image in work.glob('*.img'):
        assert not command('losetup', '-j', image)
    return 0 if qualified else 1


if __name__ == '__main__':
    raise SystemExit(main())
