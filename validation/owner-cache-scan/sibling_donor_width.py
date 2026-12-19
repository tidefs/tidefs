#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check whether small cold sibling copies can fund one mounted refill."""

import argparse
from contextlib import ExitStack
from hashlib import shake_256
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from time import clock_gettime_ns, monotonic_ns
from uuid import UUID

from cache_lifecycle import ROOT, scan, status, unmount
from cache_watch import digest
from concurrent_warm import cpu_steal, process_cpu_clock
from interleaved import advised
from run import PAYLOAD_LIMIT as LIMIT, mounted
from warm_timing import summary

PAYLOAD = LIMIT // 2 - (24 << 10)
WIDTHS = dict(wide=96 << 10, narrow=64 << 10)
TARGET = shake_256(b'donor-target').digest(92 << 10)
KEYS = ('hits', 'misses', 'fills', 'refused_fills', 'evictions', 'sibling_evictions',
        'pressure_deferrals', 'pressure_retry_failures', 'sibling_grants', 'sibling_grant_bytes')


def files(root, width):
    for i, size in enumerate(range(0, PAYLOAD, width)):
        length = min(width, PAYLOAD - size)
        yield root / f'entry-{i}', shake_256(f'{root.parent.name}/{width}/{i}'.encode()).digest(length)


def current(pool):
    outer = status(pool)
    assert outer['mounted_cache_host_admission'] == 'reserved', outer
    c = outer['mounted_read_cache']
    assert c['activity'] is not None and c['residency'] is not None, c
    assert (c['limit_bytes'], c['dataset_limit_bytes']) == (LIMIT, LIMIT // 2), c
    rows = {r['dataset_id']: r for r in c['datasets']}
    assert c['retained_bytes'] == sum(r['retained_bytes'] for r in rows.values()), c
    for row in rows.values():
        r = row['mount_residency']
        assert row['retained_bytes'] == r['table_bytes'] + r['whole_file_bytes'], row
        assert r['windows'] == 0, row
    return c, rows


def diff(old, new):
    return {k: new['activity'][k] - old['activity'][k] for k in KEYS}


def probe(f):
    fd = f.fileno()
    os.posix_fadvise(fd, 0, len(TARGET), os.POSIX_FADV_DONTNEED)
    start = monotonic_ns()
    got = os.pread(fd, len(TARGET), 0)
    spent = monotonic_ns() - start
    assert got == TARGET
    return spent


def measure(pool, layout, donors, ids, trial, retry_samples):
    with ExitStack() as first, ExitStack() as second:
        width = WIDTHS[layout]
        for donor, fds in zip(donors, (first, second)):
            for path, body in files(donor / layout, width):
                f = advised(fds.enter_context(path.open('rb', buffering=0)))
                assert f.read(len(body)) == body, path
        before, rows = current(pool)
        charges = {i: row['retained_bytes'] for i, row in rows.items()}
        assert charges.keys() == set(ids), charges
        assert all(row['mount_residency']['whole_file_bytes'] == PAYLOAD for row in rows.values()), rows
        assert all(row['mount_residency']['whole_files'] == (PAYLOAD + width - 1) // width for row in rows.values()), rows
        free = LIMIT - before['retained_bytes']
        assert 0 < free < len(TARGET), free
        with advised((pool.mnt / 'want').open('rb', buffering=0)) as f:
            probe(f)
            initial, first_rows = current(pool)
            assert diff(before, initial) == dict.fromkeys(KEYS, 0) | dict(
                misses=1, refused_fills=1, pressure_deferrals=1), diff(before, initial)
            assert first_rows.keys() == rows.keys() and before['retained_bytes'] == initial['retained_bytes']
            clock = process_cpu_clock(pool.owner.pid)
            steal, ticks = cpu_steal()['cpu']
            cpu = clock_gettime_ns(clock)
            start = monotonic_ns()
            intervals = [probe(f) for _ in range(retry_samples)]
            wall = monotonic_ns() - start
            cpu = clock_gettime_ns(clock) - cpu
            end_steal, end_ticks = cpu_steal()['cpu']
            after, final_rows = current(pool)
            active = diff(before, after)
            if layout == 'wide':
                credit = active['sibling_grant_bytes']
                assert active == dict.fromkeys(KEYS, 0) | dict(hits=retry_samples - 1, misses=2, fills=1, refused_fills=1,
                    evictions=1, sibling_evictions=1, pressure_deferrals=1, sibling_grants=1,
                    sibling_grant_bytes=credit), active
                assert len(TARGET) <= credit <= width, credit
                assert final_rows[ROOT]['retained_bytes'] == credit, final_rows
                assert before['retained_bytes'] + credit - width == after['retained_bytes']
            else:
                assert active['hits'] == active['sibling_grants'] == active['evictions'] == active['fills'] == 0, active
                assert active['misses'] == active['refused_fills'] == 1 + retry_samples, active
                assert active['pressure_retry_failures'] == retry_samples, active
                assert before['retained_bytes'] == after['retained_bytes'], (before, after)
            print(json.dumps(dict(trial=trial, layout=layout, donor_width=width, charges=charges,
                                  free=free, before_detach=active, timed_reads=retry_samples,
                                  pread=summary(intervals), wall_ns=wall, owner_cpu_ns=cpu,
                                  guest_steal_ticks=end_steal - steal, guest_cpu_ticks=end_ticks - ticks)), flush=True)
            first.close()
            unmount(pool, f'{pool.name}/{donors[0].name}')
            assert not mounted(donors[0]), donors[0]
            released, remaining = current(pool)
            assert ids[0] not in remaining and ids[1] in remaining, remaining
            probe(f)
            probe(f)
            final, _ = current(pool)
            recovery = diff(released, final)
            assert recovery == dict.fromkeys(KEYS, 0) | (
                dict(hits=2) if layout == 'wide' else dict(hits=1, misses=1, fills=1)), recovery
            print(json.dumps(dict(trial=trial, layout=layout, after_detach=recovery)), flush=True)


def run(cli, scratch, *, pilot, retry_samples):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='sibling-donor-width-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        donors = [pool.mnt / name for name in ('first', 'second')]
        ids = []
        try:
            with pool.member.open('xb') as f:
                f.truncate(512 << 20)
            pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
            pool.mount('seed', '--options', 'noatime')
            assert (pool.mnt / 'want').write_bytes(TARGET) == len(TARGET)
            for donor in donors:
                row = json.loads(pool.ctl('dataset', 'create', 'filesystem', f'{pool.name}/{donor.name}', '--json'))
                assert row['mountpoint'] == str(donor) and mounted(donor), row
                ids.append(UUID(row['id']).hex)
                for layout, width in WIDTHS.items():
                    (donor / layout).mkdir()
                    for path, body in files(donor / layout, width):
                        assert path.write_bytes(body) == len(body), path
                    print(json.dumps(dict(seeded=donor.name, layout=layout, payload_bytes=PAYLOAD)), flush=True)
            sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
            pool.export()
            order = ('wide', 'narrow') if pilot else ('wide', 'narrow', 'narrow', 'wide')
            for i, layout in enumerate(order):
                pool.mount(f'check-{i}', '--options', 'noatime')
                for donor in donors:
                    if not mounted(donor):
                        pool.ctl('fs', 'mount', f'{pool.name}/{donor.name}', donor)
                    assert mounted(donor)
                measure(pool, layout, donors, ids, i, retry_samples)
                pool.export()
            sealed = digest(pool.member)
            pool.mount('verify', '--read-only', '--options', 'noatime')
            assert (pool.mnt / 'want').read_bytes() == TARGET
            checked = 1
            for donor in donors:
                # The detached dataset is not necessarily auto-mounted.
                if not mounted(donor):
                    pool.ctl('fs', 'mount', f'{pool.name}/{donor.name}', donor, '--read-only')
                for layout, width in WIDTHS.items():
                    for path, body in files(donor / layout, width):
                        assert path.read_bytes() == body, path
                        checked += 1
            pool.export()
            assert digest(pool.member) == sealed
            print(json.dumps(dict(verified=checked, sealed=sealed)), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--pilot', action='store_true')
    p.add_argument('--retry-samples', type=int, choices=(16, 512), default=16)
    args = p.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), pilot=args.pilot,
        retry_samples=args.retry_samples)
