#!/usr/bin/env python3
"""Check manifest reuse, worker read I/O, and child status across remount."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import mmap
import os
import subprocess as sp
from pathlib import Path
import tempfile
import time


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


mixed = load('mixed-reads')
worker_reads = load('pinned-manifest').worker_reads
ROOT = '00000000-0000-0000-0000-000000000000'
EMPTY = dict(hits=0, misses=0, fills=0, retained_entries=0, retained_bytes=0,
             size_bypasses=0, budget_refusals=0)


def sample(pool, text=False):
    raw = pool.status()['mounted_direct_manifest_cache']
    rows = {r['dataset_id']: r['stats'] for r in raw['datasets']}
    if text:
        lines = [line.strip() for line in pool.status(text=True).splitlines()]
        for prefix, stats in [('pinned manifest cache (Pool)', raw['pool'])] + [
            (f'pinned manifest dataset {key}', value) for key, value in rows.items()
        ]:
            line, = [line for line in lines if line.startswith(prefix + ': ')]
            assert dict(part.split('=') for part in line[len(prefix) + 2:].split()) == {
                k: str(v) for k, v in stats.items()
            }, (line, stats)
    return raw['pool'], rows


def main(cli, scratch, reference, retained, timing):
    mixed.require_private_runtime()
    mixed.configure('one')
    slotdir = Path('/run/tidefs/worker-slots')
    slotdir.mkdir(mode=0o755)
    (slotdir / 'limit').write_text('3\n')
    for i in range(3):
        (slotdir / f'slot-{i}').touch(exist_ok=False)
    span = mixed.DIRECT
    other_data = b'Q' * (4 * span)
    with tempfile.TemporaryDirectory(prefix='child-manifest-', dir=scratch) as work, ExitStack() as stack:
        work = Path(work)
        pool = mixed.Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        child, sibling = work / 'child', work / 'sibling'
        datasets = [(f'{pool.name}/{path.name}', path) for path in (child, sibling)]
        for _, path in datasets:
            path.mkdir()

        def mount(item):
            name, path = item
            pool.ctl('filesystem', 'mount', name, path)
            assert mixed.mounted(path)
            assert os.statvfs(path).f_flag & os.ST_NOATIME

        def unmount(item):
            name, path = item
            pool.ctl('filesystem', 'unmount', name)
            assert not mixed.mounted(path)

        def unmount_on_error():
            # This namespace and both mountpoints belong to this fixture.
            for _, path in reversed(datasets):
                if mixed.mounted(path):
                    sp.run(['umount', '-l', '--', path], check=True, timeout=10)

        stack.callback(unmount_on_error)

        def write(path, data):
            with path.open('xb', buffering=0) as writer:
                assert writer.write(data) == len(data)
                os.fsync(writer.fileno())

        pool.seed()
        pool.mount('seed-child')
        for dataset, _ in datasets:
            pool.ctl('dataset', 'create', 'filesystem', dataset, '--no-mount')
        mount(datasets[0])
        mixed.seed_large(child)
        write(child / 'payload', mixed.SMALL)
        mount(datasets[1])
        write(sibling / 'large', other_data)
        for item in reversed(datasets):
            unmount(item)
        pool.export()
        pool.mount('measured-child', '--options', 'noatime', '--active-worker-limit', '3')
        mount(datasets[0])
        if timing:
            mixed.read_pairs(child, True, 64)
            for i in range(3):
                before = pool.activity()
                result = mixed.read_pairs(child, True, 512)
                after = pool.activity()
                delta = {key: after[key] - before[key] for key in ('hits', 'fills', 'fixed_reads_deferred',
                         'fixed_reads_inline_busy', 'fixed_reads_inline_unavailable')}
                assert delta['hits'] in (512, 513) and delta['fills'] == 0, delta
                assert sum(n for k, n in delta.items() if k.startswith('fixed_reads_')) == 512, delta
                print(json.dumps(dict(batch=i, activity=delta, **result)), flush=True)
            unmount(datasets[0])
            pool.export()
            return
        if retained:
            assert sample(pool)[0] == EMPTY
            child_id, = set(sample(pool)[1]) - {ROOT}
        mount(datasets[1])
        if retained:
            sibling_id, = set(sample(pool)[1]) - {ROOT, child_id}
            assert all(row == EMPTY for row in sample(pool, text=True)[1].values())
        with ExitStack() as handles:
            direct = os.open(child / 'large', os.O_RDONLY | os.O_DIRECT)
            handles.callback(os.close, direct)
            buf = handles.enter_context(mmap.mmap(-1, span))

            def read(i):
                offset = span * (17 * i % mixed.WINDOWS)
                assert os.preadv(direct, [buf], offset) == span
                assert buf[:] == mixed.LARGE[offset:offset + span]

            read(0)
            before = pool.activity()
            if retained:
                before_stats, _ = sample(pool)
            start = worker_reads(pool.owner)
            for i in range(1, 65):
                read(i)
            commands = worker_reads(pool.owner) - start
            after = pool.activity()
            deferred = after['fixed_reads_deferred'] - before['fixed_reads_deferred']
            assert deferred >= 48, (deferred, before, after)
            assert deferred + after['fixed_reads_inline_busy'] - before['fixed_reads_inline_busy'] == 64
            assert after['fixed_reads_inline_unavailable'] == before['fixed_reads_inline_unavailable']
            rate = commands / deferred
            if reference is not None:
                assert rate < reference, (rate, reference)
            if retained:
                stats, rows = sample(pool, text=True)
                assert stats == rows[child_id] and rows[ROOT] == rows[sibling_id] == EMPTY
                hits = stats['hits'] - before_stats['hits']
                misses = stats['misses'] - before_stats['misses']
                assert hits > 0 and hits + misses == deferred, (before_stats, stats, deferred)
                assert stats['fills'] > 0 and stats['fills'] <= stats['misses'], stats
                # The carrier may drop the view during the batch. Take a
                # fresh read to witness live bytes before testing close.
                for i in range(4):
                    if stats['retained_entries'] == 1:
                        break
                    read(i)
                    stats, rows = sample(pool)
                assert stats == rows[child_id]
                assert stats['retained_entries'] == 1 and 0 < stats['retained_bytes'] <= 16 * 1024, stats
                resident = stats
            with (sibling / 'large').open('rb', buffering=0) as handle:
                assert os.pread(handle.fileno(), span, 0) == other_data[:span]
        if retained:
            for _ in range(20):
                stats, rows = sample(pool)
                if stats['retained_entries'] == 0:
                    break
                time.sleep(.025)
            assert stats['retained_entries'] == stats['retained_bytes'] == 0, stats
            assert stats == rows[child_id] == dict(resident, retained_entries=0, retained_bytes=0), (stats, rows)
        unmount(datasets[0])
        if retained:
            retired, rows = sample(pool, text=True)
            assert retired == stats and rows == {ROOT: EMPTY, sibling_id: EMPTY}, (retired, rows)
            mount(datasets[0])
            assert sample(pool) == (stats, {ROOT: EMPTY, sibling_id: EMPTY, child_id: EMPTY})
            unmount(datasets[0])
        unmount(datasets[1])
        pool.export()
        result = dict(deferred=deferred, worker_read_syscalls=commands, syscalls_per_worker_read=rate)
        if retained:
            result.update(hits=hits, misses=misses, resident=resident, retired=retired)
        print(json.dumps(result), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', type=float)
    parser.add_argument('--retained', action='store_true')
    parser.add_argument('--timing', action='store_true')
    args = parser.parse_args()
    assert __debug__ and not (args.retained and args.timing)
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.reference, args.retained, args.timing)
