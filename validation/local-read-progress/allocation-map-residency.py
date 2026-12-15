#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the live allocation-map budget on mounted datasets."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time
from uuid import UUID

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, mounted, require_private_runtime

ROOT = str(UUID(int=0))
EMPTY = dict(live_bytes=0, retained_root_bytes=0)


def sample(pool, *, text=False):
    report = pool.status()['mounted_inode_cache']
    total = report['allocation_maps']
    rows = {str(UUID(r['dataset_id'])): r['allocation_maps'] for r in report['datasets']
            if r['allocation_maps'] is not None}
    for r in report['datasets']:
        maps = r['allocation_maps']
        if maps is not None:
            assert sum(maps.values()) <= r['retained_bytes'], r
    assert sum(total.values()) <= report['retained_bytes'] <= report['limit_bytes'], report
    assert total == {k: sum(row[k] for row in rows.values()) for k in EMPTY}, (total, rows)
    if text:
        lines = [line.strip() for line in pool.status(text=True).splitlines()]
        block = lines[lines.index(next(line for line in lines if line.startswith('mounted inode cache:'))):]
        observed = [line.removeprefix('allocation maps: ') for line in block if line.startswith('allocation maps: ')]
        compare = lambda maps: ' '.join(f'{key}={maps[key]}' for key in EMPTY)
        assert observed[0] == compare(total), (observed, total)
        for maps in rows.values():
            assert compare(maps) in observed[1:], (observed, rows)
    return total, rows


def write(path, data):
    with path.open('xb', buffering=0) as writer:
        assert writer.write(data) == len(data)
        os.fsync(writer.fileno())


def main(cli, scratch):
    require_private_runtime()
    configure('one')
    payload = b'tidefs allocation-map fixture\n' * 8192
    with tempfile.TemporaryDirectory(prefix='allocation-map-residency-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        child = work / 'child'
        child.mkdir()
        name = f'{pool.name}/child'

        def cleanup_child():
            if mounted(child):
                sp.run(['umount', '-l', '--', child], check=True, timeout=10)

        stack.callback(cleanup_child)
        pool.seed()
        pool.mount('measured', '--options', 'noatime')
        dataset = str(UUID(json.loads(pool.ctl('dataset', 'create', 'filesystem', name, '--no-mount', '--json'))['id']))
        pool.ctl('filesystem', 'mount', name, child)
        assert mounted(child)
        assert sample(pool)[0] == EMPTY

        file = pool.mnt / 'map'
        alias = pool.mnt / 'alias'
        sibling = child / 'keep'
        write(file, payload)
        write(sibling, payload)
        total, rows = sample(pool, text=True)
        root_map, child_map = rows[ROOT], rows[dataset]
        assert root_map['live_bytes'] > 0 and child_map['live_bytes'] > 0, (total, rows)
        assert total['retained_root_bytes'] == 0, total

        os.link(file, alias)
        file.unlink()
        assert sample(pool)[1][ROOT] == root_map
        with alias.open('rb', buffering=0) as reader:
            alias.unlink()
            assert sample(pool)[1][ROOT] == root_map
            assert reader.read() == payload
        for _ in range(50):
            _, rows = sample(pool)
            if rows.get(ROOT, EMPTY) == EMPTY:
                break
            time.sleep(.02)
        else:
            raise AssertionError(('last close did not release root map', rows))
        assert rows[dataset] == child_map

        pool.ctl('filesystem', 'unmount', name)
        assert not mounted(child)
        total, rows = sample(pool, text=True)
        assert total == EMPTY and dataset not in rows, (total, rows)
        pool.export()
        pool.mount('fresh', '--options', 'noatime')
        assert not file.exists() and not alias.exists()
        pool.ctl('filesystem', 'mount', name, child)
        assert sibling.read_bytes() == payload
        assert sample(pool, text=True)[0] == EMPTY
        pool.ctl('filesystem', 'unmount', name)
        pool.export()
        print(json.dumps(dict(root_live_bytes=root_map['live_bytes'], child_live_bytes=child_map['live_bytes'],
                              released_after_close=True, child_detached=True, fresh_import_empty=True)), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    args = p.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True))
