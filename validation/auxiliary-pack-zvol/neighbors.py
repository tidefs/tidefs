# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure a paced 4 KiB reader alone and with a paced 128 KiB peer."""
import argparse
import contextlib
import hashlib
import importlib.util
import json
import mmap
import multiprocessing as mp
import os
from pathlib import Path
import random
import re
import time

spec = importlib.util.spec_from_file_location('guest_placement', Path(__file__).with_name('placement.py'))
placement = importlib.util.module_from_spec(spec)
spec.loader.exec_module(placement)
fixture = placement.fixture


@contextlib.contextmanager
def zvol(work, data, *, verify_reopen=None):
    image = work / 'vdev.img'
    with image.open('xb') as fd:
        fd.truncate(128 << 20)
    loop = fixture.command('losetup', '--find', '--show', image)
    pool = 'tidefs_peer_' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    active = False
    try:
        fixture.command('zpool', 'create', '-o', 'ashift=12', '-O', 'mountpoint=none', pool, loop)
        active = True
        fixture.command('zfs', 'create', '-V', str(fixture.SIZE), '-b', '4096', '-o', 'compression=off',
                        '-o', 'primarycache=all', '-o', 'sync=standard', f'{pool}/read')
        dev = Path('/dev/zvol', pool, 'read')
        fixture.wait_for(dev.is_block_device, lambda: f'no zvol device at {dev}')
        fixture.seed(dev, data)
        fixture.command('zpool', 'sync', pool)
        yield dev
        if verify_reopen is not None:
            fixture.command('zpool', 'export', pool)
            active = False
            fixture.command('zpool', 'import', '-d', loop, pool)
            active = True
            fixture.wait_for(dev.is_block_device, lambda: f'no reopened zvol device at {dev}')
            verify_reopen(dev)
    finally:
        if active:
            fixture.command('zpool', 'export', pool)
        fixture.command('losetup', '--detach', loop)


def p95(values):
    return sorted(values)[(len(values) * 95 + 99) // 100 - 1] / 1e6


def reader(send, dev, data, size, offsets, period, start, cpu, report_window=False):
    os.sched_setaffinity(0, {cpu})
    assert os.sched_getaffinity(0) == {cpu}
    service, offered, dispatch = [], [], []
    before = time.process_time_ns()
    with send, fixture.direct(dev, os.O_RDONLY) as fd, mmap.mmap(-1, size) as page:
        assert time.monotonic_ns() < start, 'reader did not start before first slot'
        for i, at in enumerate(offsets):
            target = start + i * period
            while (remaining := target - time.monotonic_ns()) > 0:
                time.sleep(remaining / 1e9)
            entered = time.monotonic_ns()
            count = os.preadv(fd, [page], at)
            completed = time.monotonic_ns()
            assert count == size and page[:] == data[at:at + size], (dev, at, size, count)
            service.append(completed - entered)
            offered.append(completed - target)
            dispatch.append(entered - target)
        result = dict(exact=len(offsets), offered_p95_ms=p95(offered), service_p95_ms=p95(service),
                      dispatch_p95_ms=p95(dispatch), late=sum(ns > period for ns in offered),
                      start_ns=start, last_ns=completed, cpu_ms=(time.process_time_ns() - before) / 1e6)
        if report_window:
            end = len(offsets) * period
            result['window_exact'] = sum(i * period + ns < end for i, ns in enumerate(offered))
        send.send(result)


def measure(disks, data, sizes, offsets, periods, cpus, busy):
    # Separate interpreters: no shared Python GIL during the I/O loops.
    fork = mp.get_context('fork')
    start = time.monotonic_ns() + 300_000_000
    process, receivers = [], []
    try:
        for i in range(2 if busy else 1):
            recv, send = fork.Pipe(duplex=False)
            receivers.append(recv)
            with send:
                p = fork.Process(target=reader, args=(send, disks[i], data[i], sizes[i], offsets[i],
                                                      periods[i], start, cpus[i]))
                p.start()
                process.append(p)
        result = []
        for p, recv, demand in zip(process, receivers, offsets):
            p.join(20)
            assert p.exitcode == 0 and recv.poll(), (p.pid, p.exitcode)
            row = recv.recv()
            assert row['exact'] == len(demand) and row['start_ns'] == start
            result.append(row)
        if busy:
            assert min(r['last_ns'] - start for r in result) >= (len(offsets[0]) - 2) * periods[0]
        return result
    finally:
        for p in process:
            if p.is_alive():
                p.kill()
                p.join(5)
        for recv in receivers:
            recv.close()


def run(cli, work, cpus, slots):
    mounts = [work / role for role in ('foreground', 'peer')]
    for path in mounts:
        path.mkdir(mode=0o700)
    variants = [fixture.fixture(cli, path, False, peer=(i == 1)) for i, path in enumerate(mounts)]
    _, packs, args, data = zip(*variants)
    sizes, periods = fixture.READ_SIZES, (500_000, 1_000_000)
    rng = random.Random(301)
    offsets = [[rng.randrange(0, fixture.SIZE, size) for _ in range(slots // (i + 1))]
               for i, size in enumerate(sizes)]
    sources = (('zvol', 'member', 'pack'), ('member', 'pack', 'zvol'), ('pack', 'zvol', 'member'))
    with contextlib.ExitStack() as storage:
        zdisks = [storage.enter_context(zvol(path, payload)) for path, payload in zip(mounts, data)]
        for trial, order in enumerate(sources, 1):
            for source in order:
                for shared in (trial % 2 == 0, trial % 2 != 0):
                    for busy in (trial % 2 == 0, trial % 2 != 0):
                        mask = (cpus[0], cpus[0] if shared else cpus[1])
                        batch = work / f'{trial}-{source}-{int(shared)}-{int(busy)}'
                        batch.mkdir(mode=0o700)
                        logs = [batch / f'{i}.log' for i in range(2)]
                        with contextlib.ExitStack() as carriers:
                            disks = []
                            if source == 'zvol':
                                disks = zdisks
                            else:
                                for i, cpu in enumerate(mask):
                                    dest = packs[i] if source == 'pack' else None
                                    dev, pid = carriers.enter_context(fixture.attach(
                                        ['taskset', '-c', str(cpu), *args[i]], logs[i], dest,
                                        with_pid=True, existing=disks))
                                    disks.append(dev)
                                    if dest:
                                        fixture.wait_for_packs(dest, logs[i])
                                    placement.check_server(pid, cli, {cpu})
                            for dev, payload, size, cpu in zip(disks, data, sizes, mask):
                                with placement.client_affinity({cpu}):
                                    fixture.measure(dev, payload, size, (0,))
                            before = fixture.cpu()
                            results = measure(disks, data, sizes, offsets, periods, mask, busy)
                            delta = [a - b for a, b in zip(fixture.cpu(), before)]
                        if source == 'pack':
                            for i, log in enumerate(logs):
                                warm = (0, *range(0, fixture.SIZE, sizes[i]))
                                hits = fixture.frame_reads(sizes[i], warm)
                                if i < len(results):
                                    hits += fixture.frame_reads(sizes[i], offsets[i])
                                report = log.read_text()
                                mark = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* error=None$', report, re.M)
                                assert mark and int(mark[1]) >= hits and not list(packs[i].iterdir()), report
                                print(f'{batch.name} reader {i}: {mark[1]} hits (minimum {hits}), zero fallbacks', flush=True)
                        print(json.dumps(dict(trial=trial, source=source, shared=shared, busy=busy,
                                              cpus=mask, foreground=results[0],
                                              peer=results[1] if busy else None,
                                              steal_pct=100 * delta[7] / max(1, sum(delta)))), flush=True)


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
    run(cli, work, opts.cpus, opts.slots)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
