#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure how much of a live Pool a late-reading sibling can retain."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from uuid import UUID

from rotated import FilePageResidency, scan
from run import PAYLOAD_LIMIT, ROOT, mounted


ROOT_FILES = 254
CHILD_FILES = 127
KEYS = ('hits', 'misses', 'fills', 'refill_budget_denied_bytes',
        'sibling_grants', 'sibling_evictions', 'evictions')


def sample(pool, labels):
    report = pool.status()
    cache = report['mounted_read_cache']
    assert report['mounted_cache_host_admission'] == 'reserved', report
    assert cache['limit_bytes'] == PAYLOAD_LIMIT, cache
    assert cache['sampling']['unavailable_mounts'] == 0, cache
    assert cache['retained_bytes'] <= PAYLOAD_LIMIT, cache
    held = dict.fromkeys(labels.values(), 0)
    activity = {name: dict.fromkeys(KEYS, 0) for name in labels.values()}
    for row in cache['datasets']:
        name = labels[row['dataset_id']]
        held[name] = row['retained_bytes']
        activity[name] = {key: row['mount_activity'][key] for key in KEYS}
    for row in cache['uncharged_activity']:
        activity[labels[row['dataset_id']]] = {key: row['mount_activity'][key] for key in KEYS}
    assert sum(held.values()) == cache['retained_bytes'], cache
    return held, activity


def experiment(pool):
    child = pool.mnt / 'child'
    with pool.member.open('xb') as f:
        f.truncate(1 << 30)
    pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
    pool.mount('seed', '--options', 'noatime')
    row = json.loads(pool.ctl('dataset', 'create', 'filesystem', f'{pool.name}/child', '--json'))
    assert row['mountpoint'] == str(child) and mounted(child), row
    labels = {ROOT: 'root', UUID(row['id']).hex: 'child'}
    bodies = [scan.data(i) for i in range(ROOT_FILES + CHILD_FILES)]
    paths = [pool.mnt / f'entry-{i}' if i < ROOT_FILES else child / f'entry-{i}'
             for i in range(len(bodies))]
    for path, body in zip(paths, bodies):
        assert path.write_bytes(body) == len(body), path
    for path in (child, pool.mnt):
        sp.run(['sync', '-f', path], check=True, timeout=120)
    pool.export()
    pool.mount('read', '--read-only', '--options', 'noatime')
    assert mounted(child)
    probe = FilePageResidency()
    with ExitStack() as stack:
        fds = [stack.enter_context(path.open('rb', buffering=0)) for path in paths]
        for f in fds:
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
        _, before = sample(pool, labels)
        roots, children = range(ROOT_FILES), range(ROOT_FILES, len(paths))
        for phase, name, indices in (('root-fill', 'root', roots), ('root-warm1', 'root', roots),
                                     ('root-warm2', 'root', roots), ('child-fill', 'child', children),
                                     ('child-return', 'child', children), ('root-return', 'root', roots)):
            for i in indices:
                f = fds[i]
                os.posix_fadvise(f.fileno(), 0, scan.WIDTH, os.POSIX_FADV_DONTNEED)
                assert probe.count(f) == 0, paths[i]
                assert os.pread(f.fileno(), scan.WIDTH, 0) == bodies[i], paths[i]
            held, after = sample(pool, labels)
            delta = {m: {k: after[m][k]-before[m][k] for k in KEYS} for m in labels.values()}
            assert all(v >= 0 for row in delta.values() for v in row.values()), delta
            assert delta[name]['hits'] + delta[name]['misses'] == len(indices), (phase, delta)
            assert all(delta[m]['hits'] + delta[m]['misses'] == 0 for m in delta if m != name), delta
            print(json.dumps(dict(phase=phase, checked_reads=len(indices), retained_bytes=held,
                                  activity=delta)), flush=True)
            before = after
    pool.export()
    pool.mount('verify', '--read-only', '--options', 'noatime')
    for path, body in zip(paths, bodies):
        assert path.read_bytes() == body, path
    pool.export()
    print(json.dumps({'verified_files': len(paths)}), flush=True)


def run(cli, scratch):
    scan.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='sibling-capacity-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b'x')
        try:
            experiment(pool)
        finally:
            if pool.owner is not None:
                pool.close()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    a = p.parse_args()
    assert __debug__
    run(a.tidefs.resolve(strict=True), a.scratch.resolve(strict=True))
