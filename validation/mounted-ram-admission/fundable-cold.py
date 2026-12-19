#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Choose a fundable victim through the ordinary mounted Pool owner."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from uuid import UUID

from run import PAYLOAD_LIMIT, Pool, ROOT, configure, mounted, require_private_runtime

K = 1024
DENIED = 'refill_budget_denied_bytes'


def run(cli, scratch, control, budget_bytes):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='fundable-cold-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        ballast, donor, recipient = (pool.mnt / name for name in ('ballast', 'donor', 'recipient'))
        with pool.member.open('xb') as f:
            f.truncate(512 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        ids = {pool.mnt: ROOT}
        for path in (ballast, donor, recipient):
            target = f'{pool.name}/{path.name}'
            row = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
            assert row['mountpoint'] == str(path) and mounted(path), row
            ids[path] = UUID(row['id']).hex

        def ballast_files(path):
            left = PAYLOAD_LIMIT // 2 - 192 * K
            for i in range((left + 64 * K - 1) // (64 * K)):
                size = min(left, 64 * K)
                yield path / f'entry-{i}', bytes([i % 251 + 1]) * size
                left -= size

        offered = [(donor / name, bytes([i]) * (length * K))
                   for i, (name, length) in enumerate((('large', 96), ('fundable', 76), ('small', 44)), 1)]
        live, target = (recipient / name for name in ('live', 'target'))
        old, wanted = b'a' * (64 * K), b'b' * (68 * K)
        files = (*ballast_files(pool.mnt), *ballast_files(ballast), *offered, (live, old), (target, wanted))
        for path, data in files:
            assert path.write_bytes(data) == len(data), path
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()
        pool.mount('pressure', '--options', 'noatime')
        assert all(mounted(path) for path in ids)
        with ExitStack() as reads:
            def opened(path):
                return reads.enter_context(path.open('rb', buffering=0))

            for directory in (pool.mnt, ballast):
                for path, data in ballast_files(directory):
                    assert opened(path).read(len(data)) == data, path
            # Fill once in this order. The first cold victim fits the read,
            # but dropping it would leave less than the recipient's charge.
            for path, data in offered:
                assert opened(path).read(len(data)) == data, path
            assert opened(live).read(len(old)) == old
            fd = opened(target).fileno()

            def probe():
                os.posix_fadvise(fd, 0, len(wanted), os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, len(wanted), 0) == wanted

            def snapshot():
                sample = pool.status()['mounted_read_cache']
                assert sample['sampling']['unavailable_mounts'] == sample['sampling']['busy_mounts'] == 0, sample
                rows = {r['dataset_id']: r for r in sample['datasets']}
                assert set(rows) == set(ids.values()), (ids, {d: r["retained_bytes"] for d, r in rows.items()})
                assert sum(r['retained_bytes'] for r in rows.values()) == sample['retained_bytes']
                return sample, rows

            def charges(rows):
                return {d: r['retained_bytes'] for d, r in rows.items()}

            samples = []

            def measure():
                cache, rows = snapshot()
                if budget_bytes:
                    samples.append(cache)
                return charges(rows)

            before, rows = snapshot()
            d, r = ids[donor], ids[recipient]
            held = charges(rows)
            assert 0 <= PAYLOAD_LIMIT - before['retained_bytes'] < len(wanted), held
            margin = held[d] - held[r] - len(wanted)
            assert 77 * K <= margin < 96 * K, (margin, held)
            assert rows[d]['mount_residency']['zero_chance_bytes'] == sum(len(data) for _, data in offered), rows[d]
            probe()
            assert measure() == held
            pool.activity(hits=0, pressure_deferrals=1, pressure_retry_failures=0, sibling_grants=0, sibling_evictions=0)
            probe()
            if control:
                assert measure() == held
                pool.activity(hits=0, pressure_deferrals=1, pressure_retry_failures=1, sibling_grants=0, sibling_evictions=0)
                probe()
            after, rows = snapshot()
            if budget_bytes:
                samples.append(after)
            grant = after['activity']['sibling_grant_bytes']
            assert len(wanted) <= grant < 76 * K, after
            assert charges(rows) == {**held, d: held[d] - 76 * K, r: held[r] + grant}, (held, rows)
            pool.activity(hits=0, pressure_retry_failures=int(control), sibling_grants=1, sibling_evictions=1)
            probe()
            pool.activity(hits=1, sibling_grants=1, sibling_evictions=1)
            assert os.pread(fd, 4096, len(wanted)) == b''
            if budget_bytes:
                def check(cache, denied, retired=0):
                    expected = budget_bytes == 'current'
                    assert cache['sampling']['retired_activity_complete'], cache
                    for row in cache['datasets']:
                        activity = row['mount_activity']
                        if activity is not None:
                            assert (DENIED in activity) == expected, row
                            if expected:
                                assert activity[DENIED] == (denied - retired if row['dataset_id'] == r else 0), row
                    for key, value in (('activity', denied), ('retired_activity', retired)):
                        assert (DENIED in cache[key]) == expected, cache[key]
                        if expected:
                            assert cache[key][DENIED] == value, cache[key]

                check(before, 0)
                for step, cache in enumerate(samples, 1):
                    check(cache, step * grant)
                total = len(samples) * grant
                check(snapshot()[0], total)

                def status_modes(denied, retired):
                    for flag in ('--cache-only', '--cache-activity-only'):
                        cache = json.loads(pool.ctl('pool', 'status', pool.name, flag, '--json'))['mounted_read_cache']
                        for key, value in (('activity', denied), ('retired_activity', retired)):
                            assert (DENIED in cache[key]) == (budget_bytes == 'current'), cache[key]
                            if budget_bytes == 'current':
                                assert cache[key][DENIED] == value, cache[key]
                    text = pool.status(text=True).split()
                    if budget_bytes == 'current':
                        assert f'{DENIED}={denied}' in text and f'{DENIED}={retired}' in text
                    else:
                        assert not any(word.startswith(DENIED + '=') for word in text)

                status_modes(total, 0)
                # Normalize generated dataset IDs and probe timing for build comparisons.
                compared = [dict(retained_bytes=s['retained_bytes'], residency=s['residency'],
                                 activity={k: v for k, v in s['activity'].items()
                                           if not k.endswith('_ns') and k != DENIED}) for s in [before, *samples]]
            print(f'PASS: first grant on read {3 if control else 2}; replaced 77824 bytes; funded {grant} bytes; exact warm hit', flush=True)
        if budget_bytes:
            pool.ctl('fs', 'umount', pool.name + '/recipient')
            retired_cache = pool.status()['mounted_read_cache']
            check(retired_cache, total, total)
            status_modes(total, total)
        pool.export()
        if budget_bytes:
            pool.mount('read-only-budget-check', '--read-only')
            fresh = pool.status()['mounted_read_cache']
            assert fresh['import_id'] != retired_cache['import_id'], fresh
            check(fresh, 0)
            for path, expected in files:
                assert os.statvfs(path).f_flag & os.ST_RDONLY, path
                assert path.read_bytes() == expected, path
            print(json.dumps(dict(budget_bytes=budget_bytes, control=control, grant=grant,
                                  denied=total if budget_bytes == 'current' else None,
                                  samples=compared, mounted_reads=len(files) + len(samples) + 1,
                                  eof_checks=1, read_only_files=len(files))), flush=True)
            pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--control', action='store_true')
    p.add_argument('--budget-bytes', choices=('current', 'legacy'), help='check denied growth and import lifetime')
    a = p.parse_args()
    run(a.cli, a.scratch, a.control, a.budget_bytes)
