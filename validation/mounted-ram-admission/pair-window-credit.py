#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Fund a disjoint second 4 KiB window under the mounted Pool limit."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from uuid import UUID

from run import PAYLOAD_LIMIT, Pool, ROOT, configure, mounted, require_private_runtime

PAGE = 4096
K = 1024


def run(cli, scratch, control):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    with tempfile.TemporaryDirectory(prefix='pair-window-credit-', dir=scratch) as root, ExitStack() as stack:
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

        offered = [(donor / f'cold-{i}', bytes([i + 1]) * (length * K))
                   for i, length in enumerate((8, 81, 81, 81, 81))]
        target = recipient / 'target'
        wanted = b''.join(bytes([i % 251 + 1]) * PAGE for i in range(512))
        for path, data in (*ballast_files(pool.mnt), *ballast_files(ballast), *offered, (target, wanted)):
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
            for path, data in offered:
                assert opened(path).read(len(data)) == data, path
            fd = opened(target).fileno()
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)

            def probe(page):
                offset = page * PAGE
                os.posix_fadvise(fd, offset, PAGE, os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, PAGE, offset) == wanted[offset:offset + PAGE], page

            def snapshot(files):
                cache = pool.status()['mounted_read_cache']
                assert cache['sampling']['unavailable_mounts'] == 0, cache
                rows = {r['dataset_id']: r for r in cache['datasets']}
                assert set(rows) == set(files), (ids, {d: r['retained_bytes'] for d, r in rows.items()})
                assert sum(r['retained_bytes'] for r in rows.values()) == cache['retained_bytes']
                return cache, rows

            def charges(rows):
                return {d: r['retained_bytes'] for d, r in rows.items()}

            d, r = ids[donor], ids[recipient]
            ballast_ids = set(ids.values()) - {r}
            before, rows = snapshot(ballast_ids)
            headroom = PAYLOAD_LIMIT - before['retained_bytes']
            assert PAGE + K <= headroom < 2 * PAGE, (headroom, charges(rows))
            assert rows[d]['mount_residency']['zero_chance_bytes'] == sum(len(data) for _, data in offered), rows[d]
            a, b = 23, 37
            probe(a)
            probe(a)
            first, rows = snapshot(ids.values())
            held = charges(rows)
            assert rows[r]['mount_residency']['windows'] == 1, rows[r]
            assert 0 < PAYLOAD_LIMIT - first['retained_bytes'] < PAGE, first
            pool.activity(window_fills=1, window_refused_fills=0, sibling_grants=0, sibling_evictions=0)

            probe(b)  # Learn the range without requesting a transfer.
            pool.activity(window_fills=1, window_refused_fills=0, sibling_grants=0, sibling_evictions=0)
            probe(b)  # First admission refusal must keep the original page.
            assert charges(snapshot(ids.values())[1]) == held
            pool.activity(window_fills=1, window_refused_fills=1, sibling_grants=0, sibling_evictions=0)
            probe(a)
            pool.activity(window_hits=1)
            probe(b)  # Exact repeat may use the 8 KiB donor copy.
            after, rows = snapshot(ids.values())
            if control:
                assert charges(rows) == held
                assert rows[r]['mount_residency']['windows'] == 1, rows[r]
                pool.activity(window_hits=1, window_fills=1, window_refused_fills=2, sibling_grants=0, sibling_evictions=0)
                probe(a)
                pool.activity(window_hits=2)
                print('PASS: control kept one window and refused the second again', flush=True)
            else:
                assert charges(rows) == {**held, d: held[d] - 2 * PAGE, r: held[r] + PAGE}, (held, rows)
                now = rows[r]['mount_residency']
                assert (now['windows'], now['window_bytes'], now['two_window_entries']) == (2, 2 * PAGE, 1), now
                assert rows[d]['mount_activity']['sibling_evictions'] == 1, rows[d]
                pool.activity(window_hits=1, window_fills=2, window_refused_fills=1, sibling_grants=1,
                              sibling_grant_bytes=PAGE, sibling_evictions=1, pressure_deferrals=1,
                              pressure_retry_failures=0)
                assert after['activity'].get('window_local_room_refusals', 0) == 0, after
                for page in (b, a, b):
                    probe(page)
                pool.activity(window_hits=4, window_fills=2, sibling_grants=1)
                print(f'PASS: kept both windows; granted {PAGE} bytes from one {2 * PAGE}-byte copy; 3 exact warm hits', flush=True)
            assert os.pread(fd, PAGE, len(wanted)) == b''
        pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--control', action='store_true')
    a = p.parse_args()
    run(a.cli, a.scratch, a.control)
