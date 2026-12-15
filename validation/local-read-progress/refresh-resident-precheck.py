#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count owner attribute lookups during buffered overwrites with and without a cached copy."""

import argparse
from contextlib import contextmanager, ExitStack, nullcontext
import importlib.util
import json
import os
from pathlib import Path
import random
import tempfile
from time import monotonic_ns


def load_stages():
    path = Path(__file__).with_name('mixed-read-stages.py')
    spec = importlib.util.spec_from_file_location('mixed_read_stages', path)
    stages = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(stages)
    return stages


stage = load_stages()
SIZE, WRITES = 64 << 10, 32
ATTR = r'<tidefs_local_filesystem::vfs_engine_impl::VfsLocalFileSystem as tidefs_vfs_engine::VfsEngine>::getattr$'
PROBES = {'getattr_enter': ('p', ATTR, ''), 'getattr_leave': ('r', ATTR, '')}


@contextmanager
def trace(binary):
    assert binary.is_absolute() and not any(c.isspace() or c == ':' for c in str(binary))
    group = f'tidefs_overwrite_{os.getpid()}'
    offset = stage.symbols(binary, PROBES)['getattr_enter']
    instance = stage.TRACEFS / 'instances' / group
    dynamic = stage.TRACEFS / 'uprobe_events'
    instance.mkdir()
    with ExitStack() as cleanup:
        cleanup.callback(instance.rmdir)
        (instance / 'tracing_on').write_text('0\n')
        (instance / 'trace_clock').write_text('mono\n')
        (instance / 'buffer_size_kb').write_text('128\n')
        for name, (probe, _, _) in PROBES.items():
            stage.append(dynamic, f'{probe}:{group}/{name} {binary}:0x{offset:x}')
            cleanup.callback(stage.append, dynamic, f'-:{group}/{name}')
        for name in PROBES:
            enabled = instance / 'events' / group / name / 'enable'
            enabled.write_text('1\n')
            cleanup.callback(enabled.write_text, '0\n')
        yield instance


def split_calls(instance, calls, owner):
    samples = [[] for _ in calls]
    entered = {}
    tids = {int(p.name) for p in Path(f'/proc/{owner}/task').iterdir()}
    i = 0
    for ts, tid, name, _ in stage.events(instance):
        assert tid in tids, (tid, tids)
        # The trace reader reports whole microseconds; bucket by application
        # monotonic timestamps with outward rounding.
        while i < len(calls) and ts > (calls[i][1] + 999) // 1000:
            i += 1
        assert i < len(calls) and ts >= calls[i][0] // 1000, (i, ts, calls)
        if name == 'getattr_enter':
            assert tid not in entered, (tid, entered)
            entered[tid] = (i, ts)
        else:
            assert name == 'getattr_leave', name
            begin_i, start = entered.pop(tid)
            assert begin_i == i and start <= ts, (begin_i, i, start, ts)
            samples[i].append(ts - start)
    assert not entered, entered
    return samples


def sample(pool):
    cache = pool.status()['mounted_read_cache']
    assert cache['sampling']['unavailable_mounts'] == 0 and cache['sampling']['sampled_mounts'] == 1, cache
    return cache


def observe(pool, seed, warm, traced, expect):
    path = pool.file
    body = bytearray(pool.payload)
    rng = random.Random(seed)
    changes = [(i * 197 % (SIZE - 8), rng.randbytes(8)) for i in range(WRITES)]
    calls = []
    with path.open('r+b', buffering=0) as writer:
        if warm:
            with path.open('rb', buffering=0) as reader:
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                assert os.pread(reader.fileno(), SIZE + 1, 0) == body
        before = sample(pool)
        assert before['residency']['whole_files'] == int(warm), before
        assert before['residency']['windows'] == 0, before
        with (trace(pool.cli) if traced else nullcontext()) as instance:
            if instance is not None:
                toggle = instance / 'tracing_on'
                toggle.write_text('1\n')
            try:
                for offset, data in changes:
                    start = monotonic_ns()
                    n = os.pwrite(writer.fileno(), data, offset)
                    stop = monotonic_ns()
                    assert n == len(data), n
                    calls.append((start, stop))
            finally:
                if instance is not None:
                    toggle.write_text('0\n')
            lookups = split_calls(instance, calls, pool.owner.pid) if traced else []
        if traced:
            assert {len(samples) for samples in lookups} == {expect}, lookups
        sync = monotonic_ns()
        os.fsync(writer.fileno())
        sync_ns = monotonic_ns() - sync
        for offset, data in changes:
            body[offset:offset + len(data)] = data
        after = sample(pool)
        assert after['retained_bytes'] == before['retained_bytes'], (before, after)
        assert after['residency'] == before['residency'], (before, after)
        for name, wanted in (('file_refreshes', WRITES * warm), ('file_refresh_bytes', WRITES * 8 * warm),
                             ('invalidations', 0), ('hits', 0), ('misses', 0), ('fills', 0)):
            assert after['activity'][name] - before['activity'][name] == wanted, (name, before, after)
        with path.open('rb', buffering=0) as reader:
            os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            assert os.pread(reader.fileno(), SIZE + 1, 0) == body
        if warm:
            assert sample(pool)['activity']['hits'] == after['activity']['hits'] + 1
        return dict(pwrite_ns=[end - start for start, end in calls], getattr_us=lookups, sync_ns=sync_ns), bytes(body)


def run(base, candidate, scratch, rounds, candidate_cold_lookups):
    stage.require_private_runtime()
    stage.configure('one')
    builds = (('base', base), ('candidate', candidate))
    modes = ((False, False), (True, False), (False, True), (True, True))
    with tempfile.TemporaryDirectory(prefix='refresh-precheck-', dir=scratch) as root, ExitStack() as cleanup:
        pool = stage.Pool(base, Path(root) / 'pool', b's')
        cleanup.callback(pool.close)
        pool.seed()
        verified = 0
        for seq in range(rounds):
            for i, (warm, traced) in enumerate(modes[seq:] + modes[:seq]):
                for name, binary in (builds if (seq + i) % 2 == 0 else builds[::-1]):
                    pool.cli = binary
                    tag = f'{seq}-{warm}-{traced}-{name}'
                    pool.mount(tag + '-seed', '--options', 'noatime')
                    try:
                        with pool.file.open('wb', buffering=0) as writer:
                            assert writer.write(pool.payload) == SIZE
                            os.fsync(writer.fileno())
                    finally:
                        pool.export()
                    pool.mount(tag, '--options', 'noatime')
                    try:
                        result, expected = observe(pool, 421 + seq, warm, traced,
                                                   2 if name == 'base' or warm else candidate_cold_lookups)
                    finally:
                        pool.export()
                    pool.mount(tag + '-verify', '--read-only')
                    try:
                        assert pool.file.read_bytes() == expected
                        verified += 1
                    finally:
                        pool.export()
                    print(json.dumps(dict(round=seq, warm=warm, traced=traced, build=name, **result)), flush=True)
        print(json.dumps(dict(verified_files=verified)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 5), default=2)
    parser.add_argument('--candidate-cold-lookups', type=int, choices=(1, 2), default=2,
                        help='expected attribute lookups per candidate write without a resident copy')
    args = parser.parse_args()
    assert __debug__
    run(args.baseline.resolve(strict=True), args.candidate.resolve(strict=True),
        args.scratch.resolve(strict=True), args.rounds, args.candidate_cold_lookups)
