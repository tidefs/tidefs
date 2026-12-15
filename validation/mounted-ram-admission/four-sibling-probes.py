#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Spend the bounded refill probe on siblings, not the requester."""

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


def run(cli, scratch, control):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='four-sibling-probes-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        ballast_a, ballast_b, empty, donor = (pool.mnt / name for name in ('a', 'b', 'c', 'd'))
        with pool.member.open('xb') as f:
            f.truncate(512 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        ids = {pool.mnt: ROOT}
        # Restore the siblings in catalog path order after reimport.
        for path in (ballast_a, ballast_b, empty, donor):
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

        offered = [(donor / f'cold-{i}', bytes([i + 1]) * (104 * K)) for i in range(3)]
        target = pool.mnt / 'target'
        wanted = b'a' * (68 * K)
        for path, data in (*ballast_files(ballast_a), *ballast_files(ballast_b), *offered, (target, wanted)):
            assert path.write_bytes(data) == len(data), path
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()
        pool.mount('pressure', '--options', 'noatime')
        assert all(mounted(path) for path in ids)
        with ExitStack() as reads:
            def opened(path):
                return reads.enter_context(path.open('rb', buffering=0))

            for directory in (ballast_a, ballast_b):
                for path, data in ballast_files(directory):
                    assert opened(path).read(len(data)) == data, path
            for path, data in offered:
                assert opened(path).read(len(data)) == data, path
            fd = opened(target).fileno()

            def probe():
                os.posix_fadvise(fd, 0, len(wanted), os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, len(wanted), 0) == wanted

            def snapshot():
                cache = pool.status()['mounted_read_cache']
                assert cache['sampling']['unavailable_mounts'] == 0, cache
                charges = {r['dataset_id']: r['retained_bytes'] for r in cache['datasets']}
                assert sum(charges.values()) == cache['retained_bytes'], charges
                assert ids[empty] not in charges
                return cache, charges

            before, held = snapshot()
            assert set(held) == {ids[path] for path in (ballast_a, ballast_b, donor)}, (held, ids)
            assert 0 <= PAYLOAD_LIMIT - before['retained_bytes'] < len(wanted), held
            probe()
            assert snapshot()[1] == held
            pool.activity(hits=0, pressure_deferrals=1, pressure_retry_failures=0, sibling_grants=0, sibling_evictions=0)
            probe()
            if control:
                assert snapshot()[1] == held
                pool.activity(hits=0, pressure_deferrals=1, pressure_retry_failures=1, sibling_grants=0, sibling_evictions=0)
                probe()
            after, charged = snapshot()
            d = ids[donor]
            grant = after['activity']['sibling_grant_bytes']
            assert len(wanted) <= grant < 104 * K, after
            assert charged == {**held, d: held[d] - 104 * K, ROOT: grant}, (held, charged)
            pool.activity(hits=0, pressure_retry_failures=int(control), sibling_grants=1, sibling_evictions=1)
            probe()
            pool.activity(hits=1, sibling_grants=1, sibling_evictions=1)
            assert os.pread(fd, 4096, len(wanted)) == b''
            print(f'PASS: first grant on read {3 if control else 2}; fourth sibling funded {grant} bytes; exact warm hit', flush=True)
        pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--control', action='store_true')
    a = p.parse_args()
    run(a.cli, a.scratch, a.control)
