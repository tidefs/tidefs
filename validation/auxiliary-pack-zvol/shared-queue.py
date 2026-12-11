# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare two paced readers of disjoint regions on one warm block device."""
import argparse
import contextlib
import importlib.util
import json
import os
from pathlib import Path
import random
import re

spec = importlib.util.spec_from_file_location('neighbor_fixture', Path(__file__).with_name('neighbors.py'))
neighbors = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neighbors)
fixture, placement = neighbors.fixture, neighbors.placement


def compare(cli, work, cpus, slots):
    _, packs, args, data = fixture.fixture(cli, work, False)
    sizes, periods = fixture.READ_SIZES, (500_000, 1_000_000)
    halves = (0, fixture.SIZE // 2, fixture.SIZE)
    rng = random.Random(301)
    offsets = [[rng.randrange(halves[i], halves[i + 1], size) for _ in range(slots // (i + 1))]
               for i, size in enumerate(sizes)]
    warm = [list(range(halves[i], halves[i + 1], size)) for i, size in enumerate(sizes)]
    # Each carrier/depth occupies every position once. Run idle and busy
    # on the same live device; alternate their order to avoid a warmup bias.
    arms = [('zvol', None), ('member', 1), ('pack', 8), ('member', 8), ('pack', 1)]
    with neighbors.zvol(work, data) as zdisk:
        for trial in range(5):
            for source, depth in arms[trial:] + arms[:trial]:
                dest = packs if source == 'pack' else None
                log = work / f'{trial + 1}-{source}-{depth}.log'
                if depth is None:
                    carrier = contextlib.nullcontext((zdisk, None))
                else:
                    command = args.copy()
                    command[command.index('--queue-depth') + 1] = str(depth)
                    carrier = fixture.attach(['taskset', '-c', str(cpus[0]), *command], log, dest,
                                             with_pid=True)
                with carrier as (disk, pid):
                    if dest:
                        fixture.wait_for_packs(dest, log)
                    if pid:
                        placement.check_server(pid, cli, {cpus[0]})
                        assert len(list((Path('/sys/class/block') / disk.name / 'mq').iterdir())) == 1
                    for i, cpu in enumerate(cpus):
                        with placement.client_affinity({cpu}):
                            fixture.measure(disk, data, sizes[i], warm[i], warm_offsets=())
                    busy_first = bool(trial % 2)
                    for busy in (busy_first, not busy_first):
                        before = fixture.cpu()
                        result = neighbors.measure((disk, disk), (data, data), sizes, offsets, periods, cpus, busy)
                        delta = [a - b for a, b in zip(fixture.cpu(), before)]
                        foreground = result[0]
                        print(json.dumps(dict(trial=trial + 1, source=source, depth=depth, busy=busy,
                                              foreground=foreground, peer=result[1] if busy else None,
                                              steal_pct=100 * delta[7] / max(1, sum(delta)))), flush=True)
                    if pid:
                        placement.check_server(pid, cli, {cpus[0]})
                if dest:
                    hits = sum(fixture.frame_reads(sz, w) for sz, w in zip(sizes, warm))
                    hits += 2 * fixture.frame_reads(sizes[0], offsets[0])
                    hits += fixture.frame_reads(sizes[1], offsets[1])
                    report = log.read_text()
                    seen = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* error=None$', report, re.M)
                    assert seen and int(seen[1]) == hits and not list(packs.iterdir()), (hits, report)
                    print(f'{log.stem}: {hits} frame hits, zero fallbacks', flush=True)
    with fixture.attach([*args, '--read-only'], work / 'reopen.log') as disk:
        fixture.measure(disk, data, sizes[1], range(0, fixture.SIZE, sizes[1]))
    assert not fixture.ublk_present()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--cpus', nargs=2, type=int, required=True)
    parser.add_argument('--slots', type=int, default=4096)
    opts = parser.parse_args()
    if not 1024 <= opts.slots <= 8192 or opts.slots % 2:
        parser.error('choose an even count of 1,024 to 8,192 foreground slots')
    if not set(opts.cpus) <= os.sched_getaffinity(0) or placement.topology(opts.cpus[0]) == placement.topology(opts.cpus[1]):
        parser.error('choose two allowed CPUs on different guest cores')
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), fixture.command('zfs', 'version'), opts.cpus, flush=True)
    compare(cli, work, opts.cpus, opts.slots)


if __name__ == '__main__':
    main()
