#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare warm owner reads with and without Pool status polling."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
from pathlib import Path
import random
import tempfile
from threading import Barrier, Event
from time import perf_counter_ns

from concurrent_warm import cpu_steal, scan, seed, tide_mount, tide_stats, WIDTH
from interleaved import advised
from simultaneous import checked_pread, latency, overlap, status_probe

FILES = 32
ARMS = (('none', None), ('full', 'hot'), ('cache-only', 'hot'), ('cache-only', 'peer'))


def measure(hot, peer, bodies, trial, passes, query, target):
    start = Barrier(2, timeout=15)
    done = Event()
    order = list(range(len(bodies)))
    random.Random(trial).shuffle(order)
    poll_pool = hot if target == 'hot' else peer

    def poll():
        start.wait()
        samples = []
        while not done.is_set():
            begin, end, state = status_probe(poll_pool, query)
            samples.append((begin, end, state))
            # Equal start-to-start spacing while the query can keep up.
            done.wait(max(0, .1 - (perf_counter_ns() - begin) / 1e9))
        return samples

    with ExitStack() as stack:
        fds = [advised(stack.enter_context((hot.mnt / f'entry-{i}').open('rb', buffering=0)))
               for i in range(len(bodies))]
        for _ in range(2):
            for i in order:
                checked_pread(fds[i], bodies[i])
        before = tide_stats(hot)
        peer_before = tide_stats(peer)
        assert 0 < before['retained_bytes'] <= 16 << 20
        assert peer_before['retained_bytes'] == 0
        with ThreadPoolExecutor(max_workers=1) as workers:
            poller = workers.submit(poll) if target else None
            stolen_before, ticks_before = cpu_steal()['cpu']
            if poller:
                start.wait()
            begin = perf_counter_ns()
            try:
                reads = [checked_pread(fds[i], bodies[i]) for _ in range(passes) for i in order]
            finally:
                end = perf_counter_ns()
                done.set()
            stolen_after, ticks_after = cpu_steal()['cpu']
            samples = poller.result() if poller else []
        after = tide_stats(hot)
        assert tide_stats(peer) == peer_before
    amount = len(reads)
    assert amount == len(bodies) * passes
    delta = {key: value - before[key] for key, value in after.items()}
    assert delta['hits'] == amount and delta['hit_bytes'] == amount * WIDTH, delta
    assert not any(delta[k] for k in ('misses', 'fills', 'refused_fills', 'evictions', 'retained_bytes')), delta
    samples = [(a, b, state) for a, b, state in samples if a < end and b > begin]
    simultaneous = overlap(reads, [(a, b) for a, b, _ in samples])
    if target:
        assert len(samples) >= 3 and simultaneous, (query, target, samples)
    print(json.dumps(dict(round=trial, query=query, pool=target, reads=amount,
        warm=latency(reads), elapsed_ns=end - begin,
        mib_per_second=amount * WIDTH * 1e9 / (end - begin) / (1 << 20),
        warm_overlapping=len(simultaneous),
        guest_steal_ticks=stolen_after - stolen_before, guest_cpu_ticks=ticks_after - ticks_before,
        retained_bytes=after['retained_bytes'], activity=delta,
        observations=[dict(state=state, ns=b - a) for a, b, state in samples])), flush=True)


def run(cli, scratch, rounds, passes):
    scan.require_private_runtime()
    scan.configure('two')
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='cache-polling-', dir=scratch) as root, ExitStack() as stack:
        hot, peer = [scan.Pool(cli, Path(root) / name, b's') for name in ('hot', 'peer')]
        for pool in (hot, peer):
            stack.callback(pool.close)
            pool.seed()
        with tide_mount(hot, 'seed-files') as mounted:
            seed(mounted, bodies)
        with tide_mount(peer, 'polling-peer'):
            for trial in range(rounds):
                shift = trial % len(ARMS)
                for query, target in ARMS[shift:] + ARMS[:shift]:
                    # Start each arm from a fresh owner with the same warm-up.
                    with tide_mount(hot, f'{trial}-{query}-{target}'):
                        measure(hot, peer, bodies, trial, passes, query, target)
        with tide_mount(hot, 'verify', '--read-only') as mounted:
            for i, body in enumerate(bodies):
                assert (mounted / f'entry-{i}').read_bytes() == body
    print(json.dumps(dict(verified_files=len(bodies))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', choices=(1, 4, 8), default=4, type=int)
    parser.add_argument('--passes', choices=(24, 48, 96), default=24, type=int)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.passes)
