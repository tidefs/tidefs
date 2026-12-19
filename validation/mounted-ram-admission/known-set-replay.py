#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Give a formerly hot set and a one-pass replay the same mounted prefix."""

import argparse
from contextlib import contextmanager, ExitStack, nullcontext
import json
from pathlib import Path
import random
import signal
import subprocess
import tempfile
from time import monotonic, sleep, time_ns

from overlap_fixture import BackingReads, CAP, FIELDS, WHOLE, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

COUNTERS = FIELDS + ('miss_requested_bytes', 'sibling_grants')
SUFFIXES = ('resume-a', 'repeat-b')
OBSERVE_IO = ('replay-b', 'continuation-1', 'continuation-2')


def workload(count, seed):
    a, b = ([f'{group}-{i}' for i in range(count)] for group in ('a', 'b'))
    rng = random.Random(seed)
    rng.shuffle(a)
    rng.shuffle(b)
    replay = list(reversed(b)) if seed == 0 else rng.sample(b, count)
    prefix = [(f'prime-a-{i}', a) for i in range(1, 4)]
    prefix += [(f'heat-b-{i}', b) for i in range(1, 5)]
    prefix += [(f'reheat-a-{i}', a) for i in range(1, 5)]
    return prefix + [('replay-b', replay)], rng.sample(a, count), rng.sample(b, count)


@contextmanager
def member_trace(pool, output):
    pid = pool.owner.pid
    tasks = Path(f'/proc/{pid}/task')
    # Keep traces off the measured guest partition. Inspect only this
    # owner and its private file; omit buffer contents.
    with output.with_suffix('.log').open('xb') as log:
        proc = subprocess.Popen(['strace', '-ff', '-ttt', '-s', '0', '-y', '-k',
                                 '-e', 'signal=none', '-e', 'trace=read,readv,pread64,preadv,preadv2,mmap',
                                 '-P', pool.member, '-o', output, '-p', str(pid)],
                                stdout=subprocess.DEVNULL, stderr=log)
        try:
            deadline = monotonic() + 10
            while True:
                assert proc.poll() is None and monotonic() < deadline, log.name
                try:
                    tracer = f'TracerPid:\t{proc.pid}'
                    if all(tracer in (p / 'status').read_text().splitlines() for p in tasks.iterdir()):
                        break
                except FileNotFoundError:  # Thread exited during enumeration.
                    pass
                sleep(.01)
            yield
        finally:
            assert proc.poll() is None, log.name
            proc.send_signal(signal.SIGINT)
            try:
                assert proc.wait(timeout=10) == -signal.SIGINT, log.name
                assert pool.owner.poll() is None, log.name
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=10)
                raise


def trial(pool, bodies, count, seed, suffix, backing, trace_dir):
    prefix, a, b = workload(count, seed)
    continuation = a if suffix == 'resume-a' else b
    steps = {}
    with ExitStack() as stack:
        readers = {name: open_reader(stack, pool, name) for name in bodies}
        before, _, charge = sample(pool, cache_only=True)
        assert charge == 0
        io = BackingReads(pool, backing, *OBSERVE_IO)
        for label, names in prefix + [(f'continuation-{i}', continuation) for i in (1, 2)]:
            observed = label in OBSERVE_IO
            output = trace_dir / f'{count}-{seed}-{suffix}-{label}' if trace_dir and observed else None
            with member_trace(pool, output) if output else nullcontext():
                start = io.start(label) if observed else None
                begin = time_ns()
                for name in names:
                    read(readers[name], bodies[name])
                end = time_ns()
                backing_reads = io.finish(start) if start is not None else {}
            if output:
                backing_reads['trace'] = {'prefix': output.name, 'begin_ns': begin, 'end_ns': end}
            after, resident, charge = sample(pool, cache_only=True)
            delta = {key: after[key] - before[key] for key in COUNTERS}
            assert all(value >= 0 for value in delta.values()), delta
            assert delta['hits'] + delta['misses'] == count and delta['sibling_grants'] == 0, delta
            assert delta['miss_requested_bytes'] == delta['misses'] * WHOLE, delta
            assert resident['windows'] == 0, resident
            if label in ('prime-a-3', 'heat-b-4', 'reheat-a-4'):
                assert delta['hits'] == count and resident['two_chance_bytes'] >= count * WHOLE, (label, delta, resident)
            steps[label] = delta | backing_reads | {'charge': charge, 'residency': resident}
            before = after
    return steps


def run(cli, scratch, backing, reverse, trace_dir):
    require_private_runtime()

    def filesystem(path):
        return subprocess.check_output(['findmnt', '-T', path, '-n', '-o', 'FSTYPE'], text=True, timeout=5).strip()

    assert filesystem(scratch) == ('tmpfs' if backing == 'tmpfs' else 'ext4'), (scratch, backing)
    if trace_dir:
        assert filesystem(trace_dir) == 'tmpfs' and not any(trace_dir.iterdir()), trace_dir
    configure('one')
    counts = (63, 127)
    with tempfile.TemporaryDirectory(prefix='known-set-replay-', dir=scratch) as root:
        for count in counts[::-1] if reverse else counts:
            assert (count * WHOLE < CAP) and (2 * count * WHOLE > CAP) == (count == 127)
            rng = random.Random(217)
            bodies = {f'{group}-{i}': rng.randbytes(WHOLE) for group in ('a', 'b') for i in range(count)}
            pool = Pool(cli, Path(root) / str(count), b'x')
            try:
                with pool.member.open('xb') as member:
                    member.truncate(256 << 20)
                pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
                pool.mount('seed', '--options', 'noatime')
                seed_files(pool, bodies)
                pool.export()
                for seed in (0, 71):
                    suffixes = SUFFIXES[::-1] if (seed != 0) != reverse else SUFFIXES
                    for suffix in suffixes:
                        pool.mount(f'{seed}-{suffix}', '--options', 'noatime')
                        steps = trial(pool, bodies, count, seed, suffix, backing, trace_dir)
                        pool.export()
                        print(json.dumps(dict(files_per_set=count, seed=seed, suffix=suffix,
                                              backing=backing, steps=steps)), flush=True)
                pool.mount('verify', '--read-only')
                for name, body in bodies.items():
                    assert (pool.mnt / name).read_bytes() == body, name
                pool.export()
                print(json.dumps(dict(verified_files=len(bodies))), flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--backing', choices=('tmpfs', 'ext4-cold', 'ext4-warm'), default='tmpfs')
    parser.add_argument('--reverse', action='store_true', help='reverse the size and continuation order')
    parser.add_argument('--trace-dir', type=Path, help='keep diagnostic member traces in an empty tmpfs directory')
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.backing, args.reverse,
        args.trace_dir.resolve(strict=True) if args.trace_dir else None)
