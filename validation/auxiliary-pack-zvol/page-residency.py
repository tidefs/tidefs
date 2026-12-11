# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare exact ublk reads with controlled guest payload page residency."""
import argparse
import contextlib
import ctypes
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
import re
import statistics
import time

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
BLOCK, CHUNK, SIZE = fixture.BLOCK, fixture.CHUNK, fixture.SIZE


class Pages:
    mincore = ctypes.CDLL(None, use_errno=True).mincore
    mincore.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_ubyte)]
    mincore.restype = ctypes.c_int

    def __init__(self, path, stack):
        self.path = path
        file = stack.enter_context(path.open('rb', buffering=0))
        self.fd = file.fileno()
        os.posix_fadvise(self.fd, 0, 0, os.POSIX_FADV_RANDOM)
        self.mapping = stack.enter_context(mmap.mmap(self.fd, 0, access=mmap.ACCESS_COPY))
        self.address = ctypes.addressof(ctypes.c_char.from_buffer(self.mapping))

    def resident(self, offset):
        result = ctypes.c_ubyte()
        if self.mincore(self.address + offset, BLOCK, ctypes.byref(result)):
            err = ctypes.get_errno()
            raise OSError(err, os.strerror(err), self.path)
        return bool(result.value & 1)

    def condition(self, offsets, warm):
        if warm:
            for at in offsets:
                assert len(os.pread(self.fd, BLOCK, at)) == BLOCK
            assert all(self.resident(at) for at in offsets), (self.path, offsets)
            return 0
        # A one-page advisory eviction need not remove a larger folio.
        # Drop this fixture member's page cache (not other files or guest
        # caches). Reject the run if the target pages are still resident.
        for attempt in range(10):
            os.posix_fadvise(self.fd, 0, 0, os.POSIX_FADV_DONTNEED)
            remaining = [at for at in offsets if self.resident(at)]
            if not remaining:
                return attempt
            offsets = remaining
            time.sleep(0.001)
        raise RuntimeError(f'{self.path}: pages still resident after conditioning: {remaining}')


def match_payload(pages, data):
    # Private fixture data gives an unambiguous mapping from volume chunks
    # to pages. The mounted reader still checks its own authenticated map.
    page_for = {}
    chunks = {data[at:at + CHUNK]: at // CHUNK for at in range(0, len(data) - CHUNK + 1, CHUNK)}
    for file in pages:
        # Do not fault the mapping itself: a mapped page can survive
        # DONTNEED. The mapping is only for mincore.
        for at in range(0, len(file.mapping), BLOCK):
            q = chunks.get(os.pread(file.fd, BLOCK, at)[BLOCK - CHUNK:])
            if q is not None:
                assert q not in page_for, (file.path, q)
                page_for[q] = (file, at)
    assert len(page_for) == len(chunks) == SIZE // CHUNK, (len(page_for), len(chunks))
    return page_for


def probes(disk, data, origin, copies, size, offsets, warm):
    results = []
    retries = 0
    with fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as buf:
        for at in offsets:
            rows = range(at // CHUNK, (at + size - 1) // CHUNK + 1)
            file = origin[rows.start][0]
            retries += file.condition([origin[q][1] for q in rows], warm)
            if copies:
                assert all(copy.resident(0) and copy.resident(page)
                           for copy, page in (copies[q] for q in rows)), at
            start = time.monotonic_ns()
            count = os.preadv(fd, [buf], at)
            results.append(time.monotonic_ns() - start)
            assert count == size and buf[:] == data[at:at + size], (size, at, count)
    return results, retries


def run(cli, work, samples):
    member, packs, args, data = fixture.fixture(cli, work, False)
    orders = (('warm', 'pack-warm', 'pack-cold', 'cold'),
              ('pack-warm', 'cold', 'warm', 'pack-cold'),
              ('cold', 'pack-cold', 'pack-warm', 'warm'),
              ('pack-cold', 'warm', 'cold', 'pack-warm'))
    rng = random.Random(301)
    # The last partially filled frame is outside these sampled ranges.
    offsets = {size: [rng.randrange(0, SIZE - size, size) for _ in range(samples)]
               for size in fixture.READ_SIZES}
    result = {}
    for trial, order in enumerate(orders, 1):
        for arm in order:
            log = work / f'{arm}-{trial}.log'
            dest = packs if arm.startswith('pack-') else None
            with fixture.attach(args, log, dest) as disk, contextlib.ExitStack() as stack:
                origin = match_payload([Pages(member, stack)], data)
                copies = None
                if dest is not None:
                    fixture.wait_for_packs(dest, log)
                    copies = match_payload([Pages(path, stack) for path in sorted(dest.glob('*.tpack'))], data)
                for size in fixture.READ_SIZES:
                    # Check the result byte-for-byte, but exclude setup,
                    # residency checks, and comparison from each service time.
                    before = fixture.cpu()
                    ns, retries = probes(disk, data, origin, copies, size, offsets[size], arm.endswith('warm'))
                    ns.sort()
                    delta = [a - b for a, b in zip(fixture.cpu(), before)]
                    stats = dict(p50_us=statistics.median(ns) / 1000,
                                 p95_us=ns[(95 * len(ns) + 99) // 100 - 1] / 1000,
                                 steal_pct=100 * delta[7] / max(1, sum(delta)), exact=len(ns),
                                 conditioning_retries=retries)
                    print(json.dumps(dict(stats, arm=arm, trial=trial, size=size)), flush=True)
                    result.setdefault((arm, size), []).append(stats)
            if dest is not None:
                report = log.read_text()
                hits = sum(fixture.frame_reads(size, offsets[size]) for size in offsets)
                match = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .*error=None$', report, re.M)
                assert match and int(match[1]) >= hits and not list(dest.iterdir()), report
                print(f'{arm} trial {trial}: {match[1]} hits, zero fallbacks', flush=True)
    for (arm, size), trials in sorted(result.items()):
        medians = {k: statistics.median(t[k] for t in trials) for k in ('p50_us', 'p95_us')}
        spread = {k: max(abs(t[k] / medians[k] - 1) for t in trials) * 100 for k in medians}
        print(json.dumps(dict(arm=arm, size=size, median=medians, max_deviation_pct=spread)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('work', type=Path)
    parser.add_argument('--samples', type=int, default=256)
    opts = parser.parse_args()
    cli, work = opts.cli.resolve(strict=True), opts.work.resolve()
    assert 32 <= opts.samples <= 4096
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present() and mmap.PAGESIZE == BLOCK
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    store = os.statvfs(work.parent)
    assert store.f_bavail * store.f_frsize >= 512 << 20
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), 'guest page cache only', flush=True)
    run(cli, work, opts.samples)
    assert not fixture.ublk_present()
