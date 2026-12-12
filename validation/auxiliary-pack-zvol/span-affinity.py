# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare guest CPU placements for the same canonical span build."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import random
import signal


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


carrier = load('span-carrier')
placement = load('placement')
fixture = carrier.fixture
SIZE = carrier.SIZE


def run(cli, work, cpus, samples):
    _, _, args, data = fixture.fixture(cli, work, False)
    rng = random.Random(301 + SIZE)
    offsets = [rng.randrange(0, len(data), SIZE) for _ in range(samples)]
    # Hold the carrier CPU fixed within a pair. Each placement goes first
    # once on each carrier CPU, so CPU identity cannot substitute for order.
    for trial, (server, other, order) in enumerate((
        (*cpus, ('same', 'split')),
        (*cpus[::-1], ('split', 'same')),
        (*cpus, ('split', 'same')),
        (*cpus[::-1], ('same', 'split')),
    ), 1):
        for arm in order:
            client = server if arm == 'same' else other
            command = ['taskset', '-c', str(server), *args]
            path = work / f'{trial}-{arm}'
            with fixture.attach(command, path.with_suffix('.log'), with_pid=True) as (disk, pid):
                placement.check_server(pid, cli, {server})
                fd = carrier.slot_fd(pid, disk)
                with placement.client_affinity({client}):
                    fixture.measure(disk, data, SIZE, (0,))
                    before = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                    with carrier.phases.trace(cli, os.getpid(), pid, False, carrier.events(pid, fd)) as trace:
                        measured = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                        raw = carrier.phases.collect(trace, path.with_suffix('.trace'))
                    after = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                    placement.check_server(pid, cli, {server})
                    assert os.sched_getaffinity(0) == {client}
                split = carrier.attribute(raw, os.getpid(), pid, fd, samples)
                print(json.dumps(dict(trial=trial, placement=arm, client_cpu=client, server_cpu=server,
                                      before=before, measured=measured, after=after, mean_us=split)), flush=True)


def main():
    signal.signal(signal.SIGTERM, carrier.phases.interrupted)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--cpus', nargs=2, type=int, required=True)
    parser.add_argument('--samples', type=int, choices=(256, 512, 1024, 2048), default=2048)
    opts = parser.parse_args()
    cpus = opts.cpus
    if not set(cpus) <= os.sched_getaffinity(0) or placement.topology(cpus[0]) == placement.topology(cpus[1]):
        parser.error('choose two allowed CPUs on different guest cores')
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    print(opts.sha, fixture.command('uname', '-r'), cpus, flush=True)
    work.mkdir(mode=0o700)
    run(cli, work, cpus, opts.samples)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
