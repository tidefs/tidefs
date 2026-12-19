#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure scheduled cache hits after unlink, with the mounted owner left running."""

import argparse
from contextlib import ExitStack, nullcontext
import json
import mmap
import os
from pathlib import Path
import random
import subprocess
from tempfile import TemporaryDirectory
from time import monotonic_ns, sleep

from overlap_fixture import FIELDS, WHOLE, open_reader, read, sample, seed_files
from reclaim_trace import capture_reclaim, slices, tick_offset
from run import Pool, configure, require_private_runtime

FILES = 32
UNCHANGED = tuple(key for key in FIELDS if key != 'hits') + ('miss_requested_bytes', 'sibling_grants')
WITNESS = b'tidefs mounted reclaim timing witness\n'


def scanned_member(member, key=None):
    # Read-only observation of the raw singleton fixture. The witness marks
    # one real stored chunk; its matching deletion record proves progress.
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        if key is None:
            at = media.find(WITNESS)
            assert at >= 140 and media.find(WITNESS, at + 1) == -1
            assert media[at - 140:at - 132] == b'VLOSREC1' and media[at - 44:at - 36] == b'VFSCHNK1'
            return media[at - 84:at - 52]
        at = media.find(b'VLOSREC1')
        while 0 <= at <= len(media) - 96:
            if (media[at + 10:at + 14] == b'\x03\0\x60\0'
                    and media[at + 56:at + 88] == key):
                return True
            at = media.find(b'VLOSREC1', at + 8)
        return False


def counters(pid):
    io = dict(line.split(':') for line in Path(f'/proc/{pid}/io').read_text().splitlines())
    ticks = [int(x) for x in Path('/proc/stat').read_text().splitlines()[0].split()[1:9]]
    return {k: int(io[k]) for k in ('rchar', 'wchar', 'read_bytes', 'write_bytes')} | {
        'steal_ticks': ticks[7], 'cpu_ticks': sum(ticks),
    }


def cpu_ticks(cpus):
    result = {}
    for line in Path('/proc/stat').read_text().splitlines():
        label, *fields = line.split()
        if label in cpus:
            ticks = [int(x) for x in fields[:8]]
            result[label] = ticks[7], sum(ticks)
    assert result.keys() == cpus
    return result


def steal_between(before, after):
    return {cpu: (after[cpu][0] - steal, after[cpu][1] - total)
            for cpu, (steal, total) in before.items()}


def unlink_synced(path):
    path.unlink()
    fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def timed(readers, items, rate, count):
    start = monotonic_ns()
    offers = []
    for i in range(count):
        offered = start + i * 10**9 // rate
        wait = offered - monotonic_ns()
        if wait > 0:
            sleep(wait / 10**9)
        name, body = items[i % len(items)]
        fd = readers[name]
        os.posix_fadvise(fd, 0, WHOLE, os.POSIX_FADV_DONTNEED)
        issue = monotonic_ns()
        got = os.pread(fd, WHOLE, 0)
        done = monotonic_ns()
        assert got == body, (name, i)
        offers.append((issue - offered, done - offered))
    return start, offers


def arm(cli, row, active, files, dead_body, rate, count, trace, max_steal):
    pool = Pool(cli, row, b't')
    dead = pool.mnt / 'dead'
    try:
        with pool.member.open('xb') as member:
            member.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        seed_files(pool, files | {dead.name: dead_body})
        pool.export()
        key = scanned_member(pool.member)
        pool.mount('test', '--options', 'noatime')
        with ExitStack() as stack:
            readers = {name: open_reader(stack, pool, name) for name in files}
            for name, body in files.items():
                for _ in range(3):
                    read(readers[name], body)
            assert not scanned_member(pool.member, key)
            before, shape, charge = sample(pool, cache_only=True)
            assert shape['whole_files'] == FILES and shape['whole_file_bytes'] == FILES * WHOLE
            affinity = os.sched_getaffinity(0)
            cpus = {f'cpu{cpu}' for cpu in affinity}
            assert all(os.sched_getaffinity(int(task.name)) == affinity
                       for task in Path(f'/proc/{pool.owner.pid}/task').iterdir())
            probe = capture_reclaim(pool, *trace) if trace is not None else nullcontext()
            with probe:
                if max_steal is not None:
                    ticks = cpu_ticks(cpus)
                    sleep(1)
                    preflight = steal_between(ticks, cpu_ticks(cpus))
                else:
                    preflight = None
                action = monotonic_ns()
                if active:
                    unlink_synced(dead)
                else:
                    dead.stat()  # No mutation or new debt during the control wave.
                trigger = monotonic_ns()
                previous = counters(pool.owner.pid)
                ticks = cpu_ticks(cpus)
                start, offers = timed(readers, tuple(files.items()), rate, count)
                measured = steal_between(ticks, cpu_ticks(cpus))
                now = counters(pool.owner.pid)
            intervals, open_slice = slices(trace[1]) if trace else (None, None)
            if trace and active:
                assert any(end >= action for _, end in intervals), (intervals, open_slice, trace[1])
            after, final_shape, final_charge = sample(pool, cache_only=True)
            assert (shape, charge) == (final_shape, final_charge)
            assert all(after[k] == before[k] for k in UNCHANGED), (active, after, before)
            hits = after['hits'] - before['hits']
            hit_bytes = after['hit_bytes'] - before['hit_bytes']
            retired_at_sample = scanned_member(pool.member, key)
            sample_at = monotonic_ns()
            if not active:
                assert not retired_at_sample
                unlink_synced(dead)
            deadline = monotonic_ns() + 15 * 10**9
            retired = retired_at_sample
            while not retired:
                assert pool.owner.poll() is None and monotonic_ns() < deadline, (
                    'no same-owner reclaim progress', active, now, previous, (pool.row / 'test.log').read_text())
                sleep(.25)
                retired = scanned_member(pool.member, key)
            retired_by = sample_at if retired_at_sample else monotonic_ns()
        pool.export()
        pool.mount('verify', '--read-only')
        assert not dead.exists()
        for name, body in files.items():
            assert (pool.mnt / name).read_bytes() == body, name
        pool.export()
        return {'reclaim': active, 'retired_at_sample': retired_at_sample,
                'counters': {k: now[k] - previous[k] for k in previous},
                'offer_start_after_trigger_ns': start - trigger,
                'offers_ns': offers, 'hits': hits, 'hit_bytes': hit_bytes,
                'offer_start_ns': start, 'action_ns': action, 'trigger_ns': trigger,
                'retirement_sample_ns': sample_at, 'slices_ns': intervals,
                'first_confirmed_retirement_ns': retired_by, 'unfinished_slice_ns': open_slice,
                'cpu_steal': measured, 'preflight_cpu_steal': preflight,
                'within_steal_budget': None if preflight is None else all(
                    total > 0 and 100 * stolen <= max_steal * total
                    for stolen, total in (*preflight.values(), *measured.values())),
                'cache_charge': charge, 'verified_files': len(files)}
    finally:
        pool.close()


def run(cli, scratch, pairs, rate, count, reverse, trace_dir, max_steal):
    require_private_runtime()
    fs = subprocess.check_output(['findmnt', '-T', scratch, '-n', '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs in ('tmpfs', 'ext4'), fs
    configure('one')
    rng = random.Random(217)
    files = {f'hot-{i}': rng.randbytes(WHOLE) for i in range(FILES)}
    dead_body = WITNESS + rng.randbytes((1 << 20) - len(WITNESS))
    offset = tick_offset(cli) if trace_dir else None
    with TemporaryDirectory(prefix='cache-reclaim-timing-', dir=scratch) as root:
        for pair in range(pairs):
            for active in (False, True) if (pair % 2 == reverse) else (True, False):
                name = f'{pair}-{int(active)}'
                trace = (offset, trace_dir / (name + '.trace')) if trace_dir else None
                result = arm(cli, Path(root) / name, active, files, dead_body, rate, count, trace, max_steal)
                print(json.dumps(result | {'pair': pair, 'backing': fs, 'rate': rate}), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--pairs', type=int, default=4)
    parser.add_argument('--rate', type=int, default=100)
    parser.add_argument('--reads', type=int, default=400)
    parser.add_argument('--reverse', action='store_true', help='start with the unlink arm')
    parser.add_argument('--trace-dir', type=Path, help='existing directory for raw tracefs captures on a disposable guest')
    parser.add_argument('--max-steal-percent', type=float, help='flag arms exceeding this on any allowed CPU before or during reads')
    args = parser.parse_args()
    assert __debug__ and args.pairs > 0 and args.rate > 0 and args.reads > 0
    assert args.max_steal_percent is None or 0 <= args.max_steal_percent <= 100
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.pairs,
        args.rate, args.reads, args.reverse,
        args.trace_dir.resolve(strict=True) if args.trace_dir else None, args.max_steal_percent)
