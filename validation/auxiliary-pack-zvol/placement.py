# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare guest CPU placements without tracing canonical ublk requests."""
import argparse
import contextlib
import importlib.util
from itertools import permutations
import json
import os
from pathlib import Path
import random
import re

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


@contextlib.contextmanager
def client_affinity(mask):
    previous = os.sched_getaffinity(0)
    os.sched_setaffinity(0, mask)
    try:
        assert os.sched_getaffinity(0) == mask
        yield
    finally:
        os.sched_setaffinity(0, previous)


def check_server(server, cli, mask):
    proc = Path(f'/proc/{server}')
    assert (proc / 'exe').resolve(strict=True) == cli
    for task in (proc / 'task').iterdir():
        try:
            seen = os.sched_getaffinity(int(task.name))
        except ProcessLookupError:
            continue  # An auxiliary worker may have finished.
        assert seen == mask, (server, task.name, seen, mask)


def run(cli, work, cpus, samples):
    _, packs, args, data = fixture.fixture(cli, work, False)
    unrestricted = os.sched_getaffinity(0)
    rng = random.Random(301)
    offsets = {size: [rng.randrange(0, fixture.SIZE, size) for _ in range(samples)]
               for size in fixture.READ_SIZES}
    # Each placement occupies each position twice. Each pinned placement
    # uses both CPU assignments three times. Keep all six matched trials.
    for trial, order in enumerate(permutations(('default', 'same', 'split')), 1):
        client, peer = cpus if trial % 2 else tuple(reversed(cpus))
        for placement in order:
            client_mask = unrestricted if placement == 'default' else {client}
            server_mask = client_mask if placement != 'split' else {peer}
            command = args if placement == 'default' else ['taskset', '-c', str(next(iter(server_mask))), *args]
            for source in (('member', 'pack') if trial % 2 else ('pack', 'member')):
                dest = packs if source == 'pack' else None
                log = work / f'{trial}-{placement}-{source}.log'
                with fixture.attach(command, log, dest, with_pid=True) as (disk, server):
                    if dest:
                        fixture.wait_for_packs(packs, log)
                    check_server(server, cli, server_mask)
                    for size in fixture.READ_SIZES:
                        with client_affinity(client_mask):
                            result = fixture.measure(disk, data, size, offsets[size])
                        print(json.dumps(dict(result, trial=trial, placement=placement, source=source,
                                              size=size, client_cpus=sorted(client_mask),
                                              server_cpus=sorted(server_mask))), flush=True)
                    check_server(server, cli, server_mask)
                if dest:
                    report = log.read_text()
                    hits = sum(fixture.frame_reads(size, range(0, fixture.SIZE, size))
                               + fixture.frame_reads(size, offsets[size]) for size in fixture.READ_SIZES)
                    mark = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* error=None$', report, re.M)
                    assert mark and int(mark[1]) >= hits and not list(packs.iterdir()), report
                    print(f'{trial} {placement} {source}: {mark[1]} hits (minimum {hits}), zero fallbacks', flush=True)


def topology(cpu):
    path = Path(f'/sys/devices/system/cpu/cpu{cpu}/topology')
    return tuple((path / field).read_text().strip() for field in ('physical_package_id', 'core_id'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--cpus', nargs=2, type=int, required=True)
    parser.add_argument('--samples', type=int, default=8192)
    opts = parser.parse_args()
    if not 1024 <= opts.samples <= 32768:
        parser.error('choose 1,024 to 32,768 reads per batch')
    if not set(opts.cpus) <= os.sched_getaffinity(0) or topology(opts.cpus[0]) == topology(opts.cpus[1]):
        parser.error('choose two allowed CPUs on different guest cores')
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), opts.cpus, [topology(cpu) for cpu in opts.cpus], flush=True)
    run(cli, work, opts.cpus, opts.samples)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
