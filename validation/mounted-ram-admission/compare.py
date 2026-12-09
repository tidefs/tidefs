#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare mounted FUSE cache admission with an independent synced writer."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import ctypes
import json
import mmap
import os
from pathlib import Path
import signal
import statistics
import subprocess as sp
import tempfile
import time

from run import Pool, configure, require_private_runtime


WRITES = 24
READS = 48
DEFAULT_INTERVAL_MS = 50
PAGE = os.sysconf('SC_PAGE_SIZE')
MINCORE = ctypes.CDLL(None, use_errno=True).mincore
MINCORE.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p)
MINCORE.restype = ctypes.c_int


def require_cold_pages(fd, mapping):
    os.posix_fadvise(fd, 0, len(mapping), os.POSIX_FADV_DONTNEED)
    pages = (ctypes.c_ubyte * (len(mapping) // PAGE))()
    address = ctypes.addressof(ctypes.c_ubyte.from_buffer(mapping))
    if MINCORE(address, len(mapping), pages) != 0:
        raise OSError(ctypes.get_errno(), 'mincore')
    assert not any(page & 1 for page in pages), 'the next read could hit Linux file pages'


def wait_for(deadline):
    delay = deadline - time.monotonic_ns()
    if delay > 0:
        time.sleep(delay / 1e9)


def read_one(fd, mapping, expected, deadline=None):
    if deadline is not None:
        wait_for(deadline)
    require_cold_pages(fd, mapping)
    start = time.monotonic_ns()
    data = os.pread(fd, len(expected), 0)
    stop = time.monotonic_ns()
    assert data == expected, 'wrong reader bytes'
    return [start, stop]


def write_wave(fd, start, interval_ns):
    samples = []
    for i in range(WRITES):
        data = bytes([i + 1]) * 4096
        wait_for(start + i * interval_ns)
        begin = time.monotonic_ns()
        assert os.pwrite(fd, data, 0) == len(data)
        os.fsync(fd)
        samples.append([begin, time.monotonic_ns()])
    return samples


@contextmanager
def trace_origin(pool, enabled):
    if not enabled:
        yield
        return
    base = pool.row / 'origin'
    with (pool.row / 'tracer.log').open('xb') as log:
        tracer = sp.Popen(['strace', '-ff', '-s', '0', '-yy', '-o', base, '-e',
                           'trace=pread64,preadv,preadv2', '-p', str(pool.owner.pid)], stderr=log)
        try:
            status = Path(f'/proc/{pool.owner.pid}/status')
            deadline = time.monotonic() + 5
            while True:
                assert tracer.poll() is None and time.monotonic() < deadline, 'strace did not attach'
                if f'TracerPid:\t{tracer.pid}' in status.read_text().splitlines():
                    break
                time.sleep(.025)
            yield
        finally:
            assert tracer.poll() is None, "strace stopped before detach"
            tracer.send_signal(signal.SIGINT)
            result = tracer.wait(timeout=10)
            assert result in (0, -signal.SIGINT, 128 + signal.SIGINT), result
            assert "TracerPid:\t0" in status.read_text().splitlines()


def member_reads(pool):
    name = f'<{pool.member}>'
    return sum(name in line and 'pread' in line
               for trace in pool.row.glob('origin.*') for line in trace.read_text().splitlines())


def cpu_ticks():
    # Linux guest totals exclude guest fields already included in user/nice.
    with open('/proc/stat') as stats:
        fields = [int(value) for value in stats.readline().split()[1:9]]
    return sum(fields), fields[7]


def offered_wait(samples, start, interval_ns):
    return [end - (start + i * interval_ns) for i, (_, end) in enumerate(samples)]


def p95(samples):
    return sorted(samples)[(95 * len(samples) + 99) // 100 - 1]


def compare(cli, row, policy, trace, interval_ns):
    row.mkdir()
    reader = Pool(cli, row / 'reader', b'r')
    writer = Pool(cli, row / 'writer', b'w')
    admission = 'reserved' if policy == 'one' else 'bypassed'
    with ExitStack() as stack:
        stack.callback(writer.close)
        stack.callback(reader.close)
        reader.seed()
        writer.seed()
        directory = configure(policy)
        reader.mount('test')
        writer.mount('test')  # Both arms have a bypassed writer.
        writer.assert_status('bypassed', False)
        with reader.file.open('rb', buffering=0) as source, writer.file.open('r+b', buffering=0) as sink:
            assert len(reader.payload) % PAGE == 0
            with mmap.mmap(source.fileno(), len(reader.payload), access=mmap.ACCESS_COPY) as mapping:
                fill = read_one(source.fileno(), mapping, reader.payload)
                reader.assert_status(admission, policy == 'one')
                with trace_origin(reader, trace), ThreadPoolExecutor(max_workers=1) as threads:
                    before, steal_before = cpu_ticks()
                    start = time.monotonic_ns() + 100_000_000
                    writes = threads.submit(write_wave, sink.fileno(), start, interval_ns)
                    reads = [read_one(source.fileno(), mapping, reader.payload,
                                      start + i * (interval_ns // 2)) for i in range(READS)]
                    writes = writes.result(timeout=30)
                    after, steal_after = cpu_ticks()
        reader.assert_status(admission, policy == 'one')
        reader.export()
        writer.kill()
        writer.mount('reopen')
        assert writer.file.read_bytes() == bytes([WRITES]) * 4096 + writer.payload[4096:]
        writer.export()
        for path in directory.iterdir():
            path.unlink()
        directory.rmdir()
    if trace:
        preads = member_reads(reader)
        assert policy == 'one' or preads >= READS, ('bypass missed member I/O witness', preads)
    else:
        preads = None
    reader_ns = [stop - begin for begin, stop in reads]
    writer_ns = [stop - begin for begin, stop in writes]
    reader_offered = offered_wait(reads, start, interval_ns // 2)
    writer_offered = offered_wait(writes, start, interval_ns)
    fill_ns = fill[1] - fill[0]
    return dict(policy=policy, traced=trace, origin_preads=preads, fill_ns=fill_ns,
                start=start, read_spans=reads, write_spans=writes,
                overlapping_reads=sum(any(w0 < r1 and r0 < w1 for w0, w1 in writes)
                                      for r0, r1 in reads),
                steal_percent=100 * (steal_after - steal_before) / (after - before),
                read_median_us=statistics.median(reader_ns) / 1000,
                write_median_us=statistics.median(writer_ns) / 1000,
                read_p95_us=p95(reader_ns) / 1000,
                write_p95_us=p95(writer_ns) / 1000,
                read_offered_p95_us=p95(reader_offered) / 1000,
                write_offered_p95_us=p95(writer_offered) / 1000,
                writer_slots_missed=sum(wait > interval_ns for wait in writer_offered),
                combined_wait_us=(sum(reader_offered) + sum(writer_offered) + fill_ns) / 1000)


def main(cli, scratch, pairs, trace, interval_ms):
    require_private_runtime()
    interval_ns = interval_ms * 1_000_000
    work = Path(tempfile.mkdtemp(prefix='retention-comparison-', dir=scratch))
    print(json.dumps(dict(fixture=str(work), kernel=os.uname().release, page=PAGE,
                          reads=READS, writes=WRITES, writer_interval_ns=interval_ns)), flush=True)
    for i in range(pairs):
        order = ('zero', 'one') if i % 2 == 0 else ('one', 'zero')
        for policy in order:
            row = compare(cli, work / f'{i}-{policy}', policy, trace, interval_ns)
            print(json.dumps(dict(pair=i, **row)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--pairs', type=int, choices=range(1, 7), default=4)
    parser.add_argument('--trace', action='store_true', help='count origin reads; timings are diagnostic only')
    parser.add_argument('--writer-interval-ms', type=int, default=DEFAULT_INTERVAL_MS,
                        choices=(50, 300, 600, 1200), help='offer one read per half writer interval')
    args = parser.parse_args()
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.pairs, args.trace,
         args.writer_interval_ms)
