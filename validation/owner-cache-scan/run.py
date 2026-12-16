#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure warm buffered reads before and after a scan on a disposable mount."""

import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import random
import statistics
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

WIDTH = 128 << 10
HOT = 127
MAX_SCAN = 3 * HOT
TIDE_KEYS = ('hits', 'misses', 'fills', 'scan_bypasses', 'evictions', 'refused_fills',
             'sibling_grants', 'pressure_deferrals', 'pressure_retry_failures')
ARC_KEYS = ('demand_data_hits', 'demand_data_iohits', 'demand_data_misses',
            'prefetch_data_hits', 'prefetch_data_misses', 'size', 'c', 'c_min', 'c_max')


def data(index):
    return hashlib.shake_256(f'tidefs-owner-cache-scan-{index}'.encode()).digest(WIDTH)


def seed(root):
    root.mkdir()
    for i in range(HOT + MAX_SCAN):
        with (root / f'entry-{i}').open('xb', buffering=0) as writer:
            assert writer.write(data(i)) == WIDTH
            os.fsync(writer.fileno())
    sp.run(['sync', '-f', root], check=True, timeout=120)


def tide_stats(pool):
    cache = pool.status()['mounted_read_cache']
    if cache['datasets']:
        [dataset] = cache['datasets']
        assert cache['activity'] == dataset['mount_activity'], cache
        assert cache['residency'] == dataset['mount_residency'], cache
    else:
        assert cache['retained_bytes'] == 0, cache
    return {k: cache['activity'][k] for k in TIDE_KEYS} | {
        k: cache[k] for k in ('retained_bytes', 'limit_bytes', 'dataset_limit_bytes')
    }


def arc_stats():
    rows = (line.split() for line in Path('/proc/spl/kstat/zfs/arcstats').read_text().splitlines())
    stats = {row[0]: int(row[2]) for row in rows if row and row[0] in ARC_KEYS}
    assert set(stats) == set(ARC_KEYS), stats
    return stats


def ceph_stats(socket):
    result = sp.check_output(['ceph', '--admin-daemon', str(socket), 'perf', 'dump'],
                             text=True, timeout=12)
    row = json.loads(result)['objecter']
    return {key: row[key] for key in ('osdop_read', 'osdop_sparse_read', 'op_send')}


def measure(root, carrier, trial, scan, stats, verify_protection=False, *, verify_reuse=True):
    want = [data(i) for i in range(HOT + scan)]
    with ExitStack() as stack:
        fds = []
        for i in range(len(want)):
            f = stack.enter_context((root / f'entry-{i}').open('rb', buffering=0))
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            fds.append(f.fileno())
        hot = list(range(HOT))
        random.Random(420).shuffle(hot)

        def phase(name, indices):
            initial = stats()
            times = []
            begin = time.perf_counter_ns()
            for i in indices:
                os.posix_fadvise(fds[i], 0, WIDTH, os.POSIX_FADV_DONTNEED)
                start = time.perf_counter_ns()
                got = os.pread(fds[i], WIDTH, 0)
                times.append(time.perf_counter_ns() - start)
                assert got == want[i], (carrier, trial, name, i, len(got))
            elapsed = time.perf_counter_ns() - begin
            final = stats()
            counters = {key: final[key] - initial[key] for key in final
                        if key not in ('size', 'c', 'c_min', 'c_max') and not key.endswith('_bytes')}
            assert all(value >= 0 for value in counters.values()), (initial, final)
            times.sort()
            print(json.dumps(dict(carrier=carrier, trial=trial, scan_files=scan, phase=name,
                                  requests=len(times), elapsed_ns=elapsed,
                                  p50_ns=statistics.median(times),
                                  p95_ns=times[(95 * len(times) - 1) // 100],
                                  counters=counters, after=final)), flush=True)
            return counters, final

        phase('fill', hot)
        phase('warm-1', hot)
        _, warm = phase('warm-2', hot)
        scanning, scanned = phase('scan', range(HOT, HOT + scan))
        returning, _ = phase('return', hot)
        phase('rewarm', hot)
        if verify_protection:
            def check(counters, hits=0, misses=0, fills=0, evictions=0, bypasses=0):
                assert counters == dict.fromkeys(TIDE_KEYS, 0) | dict(
                    hits=hits, misses=misses, fills=fills, evictions=evictions,
                    scan_bypasses=bypasses, refused_fills=bypasses), counters

            check(scanning, misses=scan, bypasses=scan)
            check(returning, hits=HOT)
            assert scanned['retained_bytes'] == warm['retained_bytes'], (warm, scanned)
            assert warm['limit_bytes'] == 32 << 20 and warm['dataset_limit_bytes'] == 16 << 20, warm
            assert warm['retained_bytes'] <= warm['dataset_limit_bytes'] < warm['retained_bytes'] + WIDTH
            if not verify_reuse:
                return
            # Reuse the tail of the scan, not its first observed group.
            # Keep the original open files and owner; change request order.
            replacement = list(range(scan, HOT + scan))
            random.Random(420).shuffle(replacement)
            switched, after = phase('replace', replacement)
            check(switched, misses=HOT, fills=HOT, evictions=HOT)
            assert after['retained_bytes'] == warm['retained_bytes'], (warm, after)
            reuse, _ = phase('replacement-reuse', replacement)
            check(reuse, hits=HOT)


def tidefs(cli, scratch, scans, verify_protection):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='owner-scan-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(cli, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        with pool.member.open('xb') as f:
            f.truncate(1 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        seed(pool.mnt / 'scan')
        pool.export()
        for trial, count in enumerate(scans):
            pool.mount(f'scan-{trial}', '--options', 'noatime')
            status = pool.status()
            assert status['mounted_cache_host_admission'] == 'reserved', status
            assert tide_stats(pool)['retained_bytes'] == 0
            measure(pool.mnt / 'scan', 'tidefs', trial, count, lambda: tide_stats(pool), verify_protection)
            pool.export()


def zpool(*args):
    return sp.check_output(['zpool', *args], text=True, timeout=60).strip()


def zfs(scratch, scans):
    require_private_runtime()
    assert not zpool('list', '-H', '-o', 'name'), 'expected no imported ZFS pools'
    with tempfile.TemporaryDirectory(prefix='owner-scan-', dir=scratch) as work:
        work = Path(work)
        name = 'qscan' + os.urandom(4).hex()
        member = work / 'member'
        mount = work / 'mnt'
        mount.mkdir()
        with member.open('xb') as f:
            f.truncate(1 << 30)
        zpool('create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', mount, '-O', 'atime=off',
              '-O', 'compression=off', '-O', 'checksum=blake3', name, member)
        try:
            seed(mount / 'scan')
        finally:
            zpool('export', name)
        for trial, count in enumerate(scans):
            zpool('import', '-d', member, '-o', 'cachefile=none', name)
            try:
                measure(mount / 'scan', 'openzfs', trial, count, arc_stats)
            finally:
                zpool('export', name)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest='mode', required=True)
    for mode in ('tidefs', 'zfs'):
        cmd = modes.add_parser(mode)
        cmd.add_argument('scratch', type=Path)
        cmd.add_argument('scan', type=int, nargs='+', choices=(HOT, MAX_SCAN))
        if mode == 'tidefs':
            cmd.add_argument('--cli', type=Path, required=True)
            cmd.add_argument('--verify-protection', action='store_true',
                             help='require warm-set retention and a complete switch on scan-tail reuse')
    cmd = modes.add_parser('seed-ceph')
    cmd.add_argument('root', type=Path)
    cmd = modes.add_parser('ceph')
    cmd.add_argument('root', type=Path)
    cmd.add_argument('socket', type=Path)
    cmd.add_argument('trial', type=int)
    cmd.add_argument('scan', type=int, choices=(HOT, MAX_SCAN))
    args = parser.parse_args()
    assert __debug__ and sys.platform == 'linux' and os.sysconf('SC_PAGE_SIZE') == 4096
    if args.mode == 'tidefs':
        tidefs(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.scan, args.verify_protection)
    elif args.mode == 'zfs':
        zfs(args.scratch.resolve(strict=True), args.scan)
    elif args.mode == 'seed-ceph':
        seed(args.root)
    else:
        measure(args.root, 'ceph-fuse', args.trial, args.scan, lambda: ceph_stats(args.socket))
