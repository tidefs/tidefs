# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure a 4 KiB write plus fdatasync beside an idle or paced read carrier."""
import argparse
import contextlib
import importlib.util
import json
import mmap
import multiprocessing as mp
import os
from pathlib import Path
import random
import re
import time

spec = importlib.util.spec_from_file_location('neighbor_fixture', Path(__file__).with_name('neighbors.py'))
neighbors = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neighbors)
fixture, placement = neighbors.fixture, neighbors.placement

CHUNK = 128 * 1024
PERIOD = 1_000_000


def peer(sender, ready, stop, disk, data, cpu):
    os.sched_setaffinity(0, {cpu})
    offsets = list(range(0, len(data), CHUNK))
    assert offsets and len(data) % CHUNK == 0
    ns = []
    first = last = missed = 0
    with sender, fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, CHUNK) as page:
        target = time.monotonic_ns()
        while not stop.is_set():
            remaining = target - time.monotonic_ns()
            if remaining > 0 and stop.wait(remaining / 1e9):
                break
            at = offsets[len(ns) % len(offsets)]
            enter = time.monotonic_ns()
            assert os.preadv(fd, [page], at) == CHUNK
            end = time.monotonic_ns()
            assert page[:] == data[at:at + CHUNK], (disk, at)
            ns.append(end - enter)
            last = end
            if len(ns) == 1:
                first = enter
                ready.set()
            # Do not fire catch-up bursts after a slow read; count skipped slots.
            slot = max(1, (end - target) // PERIOD + 1)
            missed += slot - 1
            target += PERIOD * slot
        sender.send(dict(reads=len(ns), first=first, last=last, stopped=time.monotonic_ns(),
                         missed=missed, p95_ms=neighbors.p95(ns)))


def writes(disk, data, order):
    write_ns, sync_ns, op_ns = [], [], []
    with fixture.direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, fixture.BLOCK) as page:
        start = time.monotonic_ns()
        for at in order:
            page[:] = data[at:at + fixture.BLOCK]
            before = time.monotonic_ns()
            assert os.pwritev(fd, [page], at) == fixture.BLOCK
            written = time.monotonic_ns()
            os.fdatasync(fd)
            end = time.monotonic_ns()
            write_ns.append(written - before)
            sync_ns.append(end - written)
            op_ns.append(end - before)
    return dict(writes=len(order), start=start, end=end, iops=len(order) * 1e9 / (end - start),
                p95_ms=neighbors.p95(op_ns), write_p95_ms=neighbors.p95(write_ns),
                sync_p95_ms=neighbors.p95(sync_ns))


def timed(disks, payload, data, order, cpus, busy):
    before = fixture.cpu()
    other = None
    if not busy:
        with placement.client_affinity({cpus[0]}):
            row = writes(disks[0], payload, order)
    else:
        ctx = mp.get_context('fork')
        recv, sender = ctx.Pipe(duplex=False)
        stop, ready = ctx.Event(), ctx.Event()
        with recv, sender:
            reader = ctx.Process(target=peer, args=(sender, ready, stop, disks[1], data, cpus[1]))
            reader.start()
            sender.close()
            try:
                assert ready.wait(8), 'no exact peer read before writer start'
                with placement.client_affinity({cpus[0]}):
                    row = writes(disks[0], payload, order)
                stop.set()
                assert recv.poll(15), 'reader did not report completed I/O'
                other = recv.recv()
                reader.join(5)
                assert reader.exitcode == 0 and other['first'] <= row['start']
                assert other['stopped'] >= row['end'] and other['last'] > row['start'] and other['reads'] > 1, (row, other)
            finally:
                stop.set()
                if reader.is_alive():
                    reader.kill()
                reader.join(5)
    delta = [a - b for a, b in zip(fixture.cpu(), before)]
    row['steal_pct'] = 100 * delta[7] / max(1, sum(delta))
    return row, other


def trial(cli, work, source, busy, cpus):
    writer, reader = work / 'writer', work / 'reader'
    writer.mkdir(parents=True, mode=0o700)
    reader.mkdir(mode=0o700)
    payload = random.Random(1276).randbytes(fixture.SIZE)
    order = list(range(0, fixture.SIZE, fixture.BLOCK))
    random.Random(606).shuffle(order)
    warm = list(range(0, fixture.SIZE, CHUNK))

    def exact(disk, want):
        fixture.measure(disk, want, CHUNK, warm, warm_offsets=())

    def check_write(disk):
        exact(disk, payload)

    writer_log, reader_log = writer / 'serve.log', reader / 'serve.log'
    with contextlib.ExitStack() as carriers:
        if source == 'zvol':
            blank = random.Random(20261209).randbytes(fixture.SIZE)
            data = random.Random(20261210).randbytes(fixture.SIZE)
            wdev = carriers.enter_context(neighbors.zvol(writer, blank, verify_reopen=check_write))
            rdev = carriers.enter_context(neighbors.zvol(reader, data))
        else:
            replayable = source == 'replayable'
            _, _, wargs, _ = fixture.fixture(cli, writer, replayable)
            _, packs, rargs, data = fixture.fixture(cli, reader, False, peer=True)
            dest = packs if source in ('pack', 'replayable') else None
            wdev, wp = carriers.enter_context(fixture.attach(
                ['taskset', '-c', str(cpus[0]), *wargs], writer_log, with_pid=True))
            rdev, rp = carriers.enter_context(fixture.attach(
                ['taskset', '-c', str(cpus[1]), *rargs], reader_log, dest, existing=(wdev,), with_pid=True))
            placement.check_server(wp, cli, {cpus[0]})
            placement.check_server(rp, cli, {cpus[1]})
            cache_mode = (Path('/sys/class/block') / wdev.name / 'queue/write_cache').read_text().strip()
            assert cache_mode == ('write through' if replayable else 'write back'), cache_mode
            if dest:
                fixture.wait_for_packs(dest, reader_log)
        with placement.client_affinity({cpus[1]}):
            exact(rdev, data)
        row, other = timed((wdev, rdev), payload, data, order, cpus, busy)
    if other:
        other['reads_per_s'] = other['reads'] * 1e9 / (other['last'] - other['first'])
    if source != 'zvol':
        completed = re.findall(r'^UBLK_BARRIER_AUDIT \{.*"type":"FLUSH".*"result":"COMPLETED"',
                               writer_log.read_text(), re.M)
        # Linux need not issue a ublk FLUSH for a device whose writes are
        # already durable. The client calls fdatasync on every arm anyway.
        assert len(completed) == (0 if replayable else len(order)), writer_log.read_text()
        assert 'shutdown phase: backend flush complete' in writer_log.read_text(), writer_log.read_text()
        row.update(write_cache=cache_mode, carrier_flushes=len(completed))
        if dest:
            report = reader_log.read_text()
            hits = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* error=None$', report, re.M)
            reads = other['reads'] if other else 0
            whole, part = divmod(reads, len(warm))
            expected = (1 + whole) * fixture.frame_reads(CHUNK, warm) + fixture.frame_reads(CHUNK, warm[:part])
            assert hits and int(hits[1]) == expected and not list(dest.iterdir()), report
            row['pack_hits'] = int(hits[1])
        with fixture.attach([*wargs, '--read-only'], writer / 'reopen.log') as disk:
            check_write(disk)
    return dict(writer=row, reader=other, exact_reopen_bytes=len(payload))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--cpus', nargs=2, type=int, required=True)
    parser.add_argument('--replayable-writer', action='store_true',
                        help='compare append-only and replayable writers with the same packed reader')
    opts = parser.parse_args()
    if not set(opts.cpus) <= os.sched_getaffinity(0) or placement.topology(opts.cpus[0]) == placement.topology(opts.cpus[1]):
        parser.error('choose two allowed CPUs on different guest cores')
    cli, work = opts.cli.resolve(strict=True), opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), fixture.command('zfs', 'version'), opts.cpus, flush=True)
    arms = ('zvol', 'pack', 'replayable') if opts.replayable_writer else ('zvol', 'member', 'pack')
    for rotation in range(3):
        for source in arms[rotation:] + arms[:rotation]:
            busy_first = bool(rotation % 2)
            for busy in (busy_first, not busy_first):
                path = work / f'{rotation + 1}-{source}-{int(busy)}'
                result = trial(cli, path, source, busy, opts.cpus)
                print(json.dumps(dict(result, rotation=rotation + 1, source=source, busy=busy)), flush=True)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
