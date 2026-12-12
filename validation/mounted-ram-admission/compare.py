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
import re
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


def require_pages(fd, mapping, resident):
    if not resident:
        os.posix_fadvise(fd, 0, len(mapping), os.POSIX_FADV_DONTNEED)
    pages = (ctypes.c_ubyte * (len(mapping) // PAGE))()
    address = ctypes.addressof(ctypes.c_ubyte.from_buffer(mapping))
    if MINCORE(address, len(mapping), pages) != 0:
        raise OSError(ctypes.get_errno(), 'mincore')
    assert all(bool(page & 1) == resident for page in pages), ('unexpected Linux page residency', resident)


def wait_for(deadline):
    delay = deadline - time.monotonic_ns()
    if delay > 0:
        time.sleep(delay / 1e9)


def read_one(fd, mapping, expected, deadline=None, resident=False):
    if deadline is not None:
        wait_for(deadline)
    require_pages(fd, mapping, resident)
    start = time.monotonic_ns()
    data = os.pread(fd, len(expected), 0)
    stop = time.monotonic_ns()
    assert data == expected, 'wrong reader bytes'
    return [start, stop]


def write_wave(fd, start, interval_ns, first=0, count=WRITES):
    samples = []
    for i in range(count):
        data = bytes([first + i + 1]) * 4096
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
        tracer = sp.Popen(['strace', '-ff', '-xx', '-s', '8', '-yy', '-o', base, '-e',
                           'trace=read,pread64,preadv,preadv2', '-p', str(pool.owner.pid)], stderr=log)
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


def trace_reads(pool):
    # Linux fuse_in_header starts with two native-endian u32 values: len and opcode.
    # Count FUSE_READ (15) separately from background positioned member reads.
    def hex_path(path):
        return ''.join(f'\\x{byte:02x}' for byte in os.fsencode(path))

    fuse = re.escape(hex_path('/dev/fuse'))
    header = re.compile(rf'^read\(\d+<{fuse}[^,]*, "((?:\\x[0-9a-f]{{2}}){{8}})"')
    name = f'<{hex_path(pool.member)}>'
    preads = fuse_reads = packets = 0
    for trace in pool.row.glob('origin.*'):
        for line in trace.read_text().splitlines():
            preads += name in line and line.startswith('pread')
            if match := header.match(line):
                raw = bytes.fromhex(match[1].replace('\\x', ''))
                packets += 1
                fuse_reads += int.from_bytes(raw[4:], byteorder=os.sys.byteorder) == 15
    return preads, fuse_reads, packets


def cpu_ticks():
    # Linux guest totals exclude guest fields already included in user/nice.
    with open('/proc/stat') as stats:
        fields = [int(value) for value in stats.readline().split()[1:9]]
    return sum(fields), fields[7]


def offered_wait(samples, start, interval_ns):
    return [end - (start + i * interval_ns) for i, (_, end) in enumerate(samples)]


def p95(samples):
    return sorted(samples)[(95 * len(samples) + 99) // 100 - 1]


def repeat_page_states(page_state):
    if page_state == 'transition':
        # A cold window followed by equal numbers of cold and resident reads.
        return [False] * (READS // 2) + [False, True] * (READS // 4)
    return [page_state == 'resident'] * READS


def compare(cli, row, policy, trace, interval_ns, page_state):
    row.mkdir()
    reader = Pool(cli, row / 'reader', b'r')
    writer = Pool(cli, row / 'writer', b'w')
    admission = 'reserved' if policy == 'one' else 'bypassed'
    page_states = repeat_page_states(page_state)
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
                                      start + i * (interval_ns // 2), resident=resident)
                             for i, resident in enumerate(page_states)]
                    writes = writes.result(timeout=30)
                    after, steal_after = cpu_ticks()
        reader.assert_status(admission, policy == 'one')
        export_start = time.monotonic_ns()
        reader.export()
        reader_export_ns = time.monotonic_ns() - export_start
        writer.kill()
        writer.mount('reopen')
        assert writer.file.read_bytes() == bytes([WRITES]) * 4096 + writer.payload[4096:]
        writer.export()
        if page_state == 'transition':
            reader.member.unlink()
            writer.member.unlink()
        for path in directory.iterdir():
            path.unlink()
        directory.rmdir()
    if trace:
        preads, fuse_reads, packets = trace_reads(reader)
        cold_reads = page_states.count(False)
        if cold_reads:
            assert fuse_reads >= cold_reads, ('cold wave missed FUSE READ witness', preads, fuse_reads, packets)
            if policy == 'zero':
                assert preads >= cold_reads, ('bypass missed member I/O witness', preads)
    else:
        preads = fuse_reads = packets = None
    reader_ns = [stop - begin for begin, stop in reads]
    writer_ns = [stop - begin for begin, stop in writes]
    reader_offered = offered_wait(reads, start, interval_ns // 2)
    writer_offered = offered_wait(writes, start, interval_ns)
    fill_ns = fill[1] - fill[0]
    windows = []
    for i in range(2):
        r = slice(i * (READS // 2), (i + 1) * (READS // 2))
        w = slice(i * (WRITES // 2), (i + 1) * (WRITES // 2))
        charge = (sum(reader_offered[r]) + sum(writer_offered[w])
                  + (fill_ns if i == 0 else reader_export_ns))
        windows.append(dict(cold_reads=page_states[r].count(False), charged_wait_ns=charge,
                            read_p95_ns=p95(reader_offered[r]), write_p95_ns=p95(writer_offered[w]),
                            missed_reads=sum(wait > interval_ns // 2 for wait in reader_offered[r]),
                            missed_writes=sum(wait > interval_ns for wait in writer_offered[w])))
    return dict(policy=policy, page_state=page_state, traced=trace, origin_preads=preads,
                fill_ns=fill_ns, reader_export_ns=reader_export_ns,
                fuse_reads=fuse_reads, fuse_packets=packets,
                start=start, read_spans=reads, write_spans=writes, windows=windows,
                overlapping_reads=sum(any(w0 < r1 and r0 < w1 for w0, w1 in writes)
                                      for r0, r1 in reads),
                steal_percent=100 * (steal_after - steal_before) / (after - before),
                read_median_us=statistics.median(reader_ns) / 1000,
                write_median_us=statistics.median(writer_ns) / 1000,
                read_p95_us=p95(reader_ns) / 1000,
                write_p95_us=p95(writer_ns) / 1000,
                read_offered_p95_us=p95(reader_offered) / 1000,
                write_offered_p95_us=p95(writer_offered) / 1000,
                reader_slots_missed=sum(wait > interval_ns // 2 for wait in reader_offered),
                writer_slots_missed=sum(wait > interval_ns for wait in writer_offered),
                wave_drain_ns=max(reads[-1][1], writes[-1][1]) - start,
                combined_wait_us=(sum(reader_offered) + sum(writer_offered) + fill_ns) / 1000)


def main(cli, scratch, pairs, trace, interval_ms, pages):
    require_private_runtime()
    interval_ns = interval_ms * 1_000_000
    work = Path(tempfile.mkdtemp(prefix='retention-comparison-', dir=scratch))
    print(json.dumps(dict(fixture=str(work), kernel=os.uname().release, page=PAGE,
                          reads=READS, writes=WRITES, writer_interval_ns=interval_ns)), flush=True)
    states = ('cold', 'resident') if pages == 'both' else (pages,)
    for i in range(pairs):
        order = ('zero', 'one') if i % 2 == 0 else ('one', 'zero')
        for state in states if i % 2 == 0 else reversed(states):
            for policy in order:
                row = compare(cli, work / f'{i}-{state}-{policy}', policy, trace, interval_ns, state)
                print(json.dumps(dict(pair=i, **row)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--pairs', type=int, choices=range(1, 7), default=4)
    parser.add_argument('--trace', action='store_true', help='count origin reads; timings are diagnostic only')
    parser.add_argument('--pages', choices=('cold', 'resident', 'both', 'transition'), default='cold',
                        help='set checked Linux page residency; transition runs cold then half resident')
    parser.add_argument('--writer-interval-ms', type=int, default=DEFAULT_INTERVAL_MS,
                        choices=(50, 300, 600, 1200), help='offer one read per half writer interval')
    args = parser.parse_args()
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.pairs, args.trace,
         args.writer_interval_ms, args.pages)
