#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Distinguish a live idle dataset from an absent read-cache carrier."""

import argparse
import json
from pathlib import Path
import tempfile
from uuid import UUID

from cache_lifecycle import ROOT, read, scan, status, unmount


def run(cli, scratch, control):
    scan.require_private_runtime()
    policy = scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='idle-datasets-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b'i')
        child = pool.mnt / 'child'
        target = pool.name + '/child'
        try:
            pool.seed()
            pool.mount('seed-child', '--options', 'noatime')
            created = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
            dataset = UUID(created['id']).hex
            child_file = child / 'payload'
            body = b'c' * len(pool.payload)
            assert child_file.write_bytes(body) == len(body)
            pool.export()

            def sample(label, idle, charged, mounts, admission='reserved'):
                narrow = status(pool)
                cache = narrow['mounted_read_cache']
                assert cache == pool.status()['mounted_read_cache'], label
                assert narrow['mounted_cache_host_admission'] == admission, narrow
                assert cache['sampling']['sampled_mounts'] == mounts, cache
                assert not cache['sampling']['unavailable_mounts'], cache
                assert {r['dataset_id'] for r in cache['datasets']} == set(charged), cache
                assert cache['retained_bytes'] == sum(r['retained_bytes'] for r in cache['datasets']), cache
                assert cache['uncharged_activity'] == cache['uncharged_history'] == [], cache
                if control:
                    assert 'idle_datasets' not in cache
                else:
                    assert cache['idle_datasets'] == sorted(idle), cache
                text = pool.status(text=True).splitlines()
                lines = [line for line in text if line.endswith(': idle read cache (0 bytes)')]
                expected = [] if control else [f'    {key}: idle read cache (0 bytes)' for key in sorted(idle)]
                assert lines == expected, (label, lines, expected)
                assert 'idle_datasets' not in status(pool, activity_only=True)['mounted_read_cache']
                print(json.dumps(dict(phase=label, idle=cache.get('idle_datasets'), charged=charged,
                                      sampled_mounts=mounts, admission=admission)))
                return cache

            pool.mount('unused', '--options', 'noatime')
            initial = sample('fresh mounted', [ROOT, dataset], [], 2)
            read(pool.file, pool.payload, repeats=1)
            both = sample('root filled', [dataset], [ROOT], 2)
            assert (both['activity']['hits'], both['activity']['fills']) == (1, 1), both
            unmount(pool, target)
            sample('child unmounted', [], [ROOT], 1)
            pool.ctl('fs', 'mount', target, child, '--read-only')
            sample('child remounted', [dataset], [ROOT], 2)
            pool.export()

            (policy / 'limit').write_text('0\n')
            pool.mount('no-host-credit', '--read-only', '--options', 'noatime')
            bypass = sample('bypassed fresh import', [ROOT, dataset], [], 2, admission='bypassed')
            assert bypass['import_id'] != initial['import_id'], bypass
            assert (pool.file.read_bytes(), child_file.read_bytes()) == (pool.payload, body)
            pool.export()
            print(json.dumps(dict(verified_files=2)))
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--control', action='store_true')
    args = parser.parse_args()
    assert __debug__
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.control)
