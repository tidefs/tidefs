# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a paced canonical reader with and without a saturated peer."""
import argparse
import contextlib
import importlib.util
import json
import mmap
import multiprocessing
import os
from pathlib import Path
import random
import signal
import time

spec = importlib.util.spec_from_file_location('neighbors', Path(__file__).with_name('neighbors.py'))
neighbors = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neighbors)
fixture = neighbors.fixture
placement = neighbors.placement
PERIOD = 500_000
PEER_SIZE = 128 * 1024


def peer_reader(send, disk, data, cpu, start, end):
    os.sched_setaffinity(0, {cpu})
    assert os.sched_getaffinity(0) == {cpu}
    offsets = range(0, len(data), PEER_SIZE)
    count = exact = 0
    first = last = None
    # Be continuously ready before the first foreground slot and after
    # the nominal end. Count peer replies in the fixed offered window.
    deadline = end + 250_000_000
    with send, fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, PEER_SIZE) as page:
        assert time.monotonic_ns() < start - 60_000_000
        while time.monotonic_ns() < deadline:
            for at in offsets:
                n = os.preadv(fd, [page], at)
                now = time.monotonic_ns()
                assert n == PEER_SIZE and page[:] == data[at:at + PEER_SIZE], (disk, at, n)
                if first is None:
                    first = now
                last = now
                count += int(start <= now < end)
                exact += 1
        send.send(dict(first_ns=first, last_ns=last, window_exact=count, exact=exact))


def measure(disks, data, offsets, client, server, busy):
    fork = multiprocessing.get_context('fork')
    start = time.monotonic_ns() + 200_000_000
    end = start + len(offsets) * PERIOD
    tasks = [(neighbors.reader, (disks[0], data[0], 4096, offsets, PERIOD, start, client, True))]
    if busy:
        tasks.append((peer_reader, (disks[1], data[1], server, start, end)))
    children = []
    before = fixture.cpu()
    try:
        for fn, args in tasks:
            recv, send = fork.Pipe(duplex=False)
            with send:
                child = fork.Process(target=fn, args=(send, *args))
                child.start()
            children.append((child, recv))
        rows = []
        for child, recv in children:
            child.join(15)
            assert child.exitcode == 0 and recv.poll(), (child.pid, child.exitcode)
            rows.append(recv.recv())
    finally:
        for child, recv in children:
            if child.is_alive():
                child.kill()
                child.join(5)
            recv.close()
    foreground = rows[0]
    assert foreground['exact'] == len(offsets) and foreground['start_ns'] == start
    peer = rows[1] if busy else None
    if peer:
        assert peer['first_ns'] < start and peer['last_ns'] > max(end, foreground['last_ns'])
        assert peer['exact'] >= peer['window_exact'] > 0
    delta = [a - b for a, b in zip(fixture.cpu(), before)]
    scale = 1e9 / (end - start)
    foreground_iops = foreground['window_exact'] * scale
    peer_iops = 0.0 if peer is None else peer['window_exact'] * scale
    return dict(foreground=foreground, peer=peer, offered_foreground_iops=1e9 / PERIOD,
                foreground_iops=foreground_iops, peer_iops=peer_iops,
                aggregate_iops=foreground_iops + peer_iops,
                aggregate_mib_s=(foreground_iops * 4096 + peer_iops * PEER_SIZE) / (1 << 20),
                steal_pct=100 * delta[7] / max(1, sum(delta)))


def run(cli, work, cpus, slots):
    runs = []
    for i, role in enumerate(('foreground', 'peer')):
        path = work / role
        path.mkdir(mode=0o700)
        runs.append(fixture.fixture(cli, path, False, peer=(i == 1)))
    rng = random.Random(301)
    offsets = [rng.randrange(0, fixture.SIZE, 4096) for _ in range(slots)]
    # Each placement/load combination occupies each order position once.
    arms = (('same', False), ('split', True), ('split', False), ('same', True))
    for trial, order in enumerate(((0, 1, 3, 2), (1, 2, 0, 3), (2, 3, 1, 0), (3, 0, 2, 1)), 1):
        server, other = cpus if trial % 2 else cpus[::-1]
        disks, pids, data = [], [], []
        with contextlib.ExitStack() as carriers:
            for i, (_, _, args, payload) in enumerate(runs):
                cmd = ['taskset', '-c', str(server), *args]
                disk, pid = carriers.enter_context(fixture.attach(cmd, work / f'{trial}-{i}.log',
                                                                  with_pid=True, existing=disks))
                placement.check_server(pid, cli, {server})
                disks.append(disk)
                pids.append(pid)
                data.append(payload)
            for arm in order:
                label, loaded = arms[arm]
                client = server if label == 'same' else other
                for i, cpu in enumerate((client, server)):
                    with placement.client_affinity({cpu}):
                        fixture.measure(disks[i], data[i], (4096, PEER_SIZE)[i], (0,))
                result = measure(disks, data, offsets, client, server, loaded)
                for pid in pids:
                    placement.check_server(pid, cli, {server})
                print(json.dumps(dict(trial=trial, placement=label, busy=loaded,
                                      client_cpu=client, server_cpu=server, **result)), flush=True)


def interrupted(_signum, _frame):
    raise SystemExit(1)


def main():
    signal.signal(signal.SIGTERM, interrupted)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--cpus', nargs=2, type=int, required=True)
    parser.add_argument('--slots', type=int, choices=(1024, 2048, 4096), default=4096)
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
    run(cli, work, cpus, opts.slots)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
