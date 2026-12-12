# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exact direct reads under paced durable updates and optional full pack rebuilds."""
import argparse
import concurrent.futures
import contextlib
import hashlib
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
import re
import shutil
import statistics
import time

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
B = fixture.BLOCK
SIZE = 8 << 20
PACK = 9 << 20
UPDATES = 5
PERIOD = 500_000_000
WINDOW = (UPDATES + 1) * PERIOD
ARMS = ('old', 'candidate', 'member', 'zvol')
ORDERS = ((0, 1, 3, 2), (1, 2, 0, 3), (2, 3, 1, 0), (3, 0, 2, 1))


def until_time(target):
    left = target - time.monotonic_ns()
    if left > 0:
        time.sleep(left / 1e9)


def pack_names(directory):
    return {p.name for p in directory.glob('*.tpack')}


def run_load(disk, data, packs):
    # Block zero is the sole mutable range. The reader samples the rest of
    # the volume, so it can verify a whole block without ordering against WRITE.
    start = time.monotonic_ns() + 150_000_000
    end = start + WINDOW
    stamps = []
    rows = []
    rng = random.Random(901)

    def writer():
        with fixture.direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, B) as page:
            for i in range(UPDATES):
                offered = start + (i + 1) * PERIOD
                until_time(offered)
                prior = pack_names(packs) if packs is not None else set()
                page[:] = bytes([i + 1]) * B
                assert os.pwritev(fd, [page], 0) == B
                os.fsync(fd)
                durable = time.monotonic_ns()
                published = None
                if packs is not None:
                    assert len(prior) == 1, prior
                    fixture.wait_for(lambda: (names := pack_names(packs)) != prior and len(names) == 1,
                                     lambda: 'pack did not replace its previous name')
                    published = time.monotonic_ns()
                assert (published or durable) < offered + PERIOD, (i, durable, published, offered)
                stamps.append((offered, durable, published))

    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as work:
        pending = work.submit(writer)
        with fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, B) as page:
            until_time(start)
            before = fixture.cpu()
            while (began := time.monotonic_ns()) < end:
                at = rng.randrange(1, SIZE // B) * B
                length = os.preadv(fd, [page], at)
                finished = time.monotonic_ns()
                assert length == B and page[:] == data[at:at+B], (disk, at, length)
                rows.append((began, finished))
            after = fixture.cpu()
        pending.result(timeout=5)
    observed = [b - a for a, b in rows]
    result = dict(iops=len(rows) * 1e9 / (max(end, rows[-1][1]) - start),
                  p95_us=sorted(observed)[(95 * len(rows) + 99) // 100 - 1] / 1000,
                  exact=len(rows), steal_pct=100 * (after[7] - before[7]) /
                  max(1, sum(b - a for a, b in zip(before, after))),
                  sync_ms=[(durable - offered) / 1e6 for offered, durable, _ in stamps],
                  replace_ms=[(published - durable) / 1e6 for _, durable, published in stamps
                              if published is not None])
    return result, rows, stamps


def compare(control, candidate, work, trials):
    data = random.Random(20261209).randbytes(SIZE)
    updated = bytes([UPDATES]) * B + data[B:]
    member = work / 'member'
    image = work / 'vdev.img'
    with image.open('xb') as f:
        f.truncate(128 << 20)
    loop = fixture.command('losetup', '--find', '--show', image)
    name = 'tfs_rebuild_' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    active = False
    try:
        fixture.command('zpool', 'create', '-o', 'ashift=12', '-O', 'mountpoint=none', name, loop)
        active = True
        fixture.command('zfs', 'create', '-V', str(SIZE), '-b', '4096', '-o', 'compression=off',
                        '-o', 'sync=standard', f'{name}/read')
        zvol = Path('/dev/zvol', name, 'read')
        fixture.wait_for(zvol.is_block_device, lambda: 'zvol not present')
        pool, volume = '07' * 16, '04' * 16
        target = f'{pool}/{volume}'
        common = ['--canonical-member', '08' * 16, '--devices', member]
        results = {arm: [] for arm in ARMS}
        for trial, order in enumerate(ORDERS[:trials], 1):
            for arm in (ARMS[i] for i in order):
                path = work / f'{trial}-{arm}'
                path.mkdir(mode=0o700)
                packs = path / 'packs' if arm in ('old', 'candidate') else None
                if packs is not None:
                    packs.mkdir(mode=0o700)
                log = path / 'attach.log'
                if arm == 'zvol':
                    fixture.seed(zvol, data)
                    fixture.command('zpool', 'sync', name)
                    carrier = contextlib.nullcontext(zvol)
                else:
                    base = control if arm != 'candidate' else candidate
                    fixture.command(base, 'pool', 'create', pool, '--file-devices', '--member-bytes',
                                    str(128 << 20), *common)
                    created = fixture.command(base, 'volume', 'create', target, '--size', str(SIZE),
                                              '--json', *common)
                    args = [base, 'block', 'attach', target, '--minimum-generation',
                            str(json.loads(created)['generation']), '--queue-depth', '8', *common]
                    with fixture.attach(args, path / 'seed.log') as disk:
                        fixture.seed(disk, data)
                    pack_args = [] if packs is None else ['--pack-copy-dir', packs, '--pack-follow',
                                                           '--pack-bytes', str(PACK)]
                    carrier = fixture.attach([*args, *pack_args], log)
                with carrier as disk:
                    if packs is not None:
                        fixture.wait_for(lambda: len(pack_names(packs)) == 1, log.read_text)
                        time.sleep(0.5)
                    # Condition the same foreground offsets on every arm.
                    verify(disk, data)
                    result, rows, stamps = run_load(disk, data, packs)
                if packs is not None:
                    report = log.read_text()
                    match = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* retired=(\d+) .* error=None$', report, re.M)
                    assert match and int(match[1]) > 0 and int(match[2]) == UPDATES + 1, report
                    assert not pack_names(packs), report
                if arm == 'zvol':
                    fixture.command('zpool', 'sync', name)
                    verify(zvol, updated)
                else:
                    with fixture.attach([*args, '--read-only'], path / 'reopen.log') as disk:
                        verify(disk, updated)
                    member.unlink()
                result.update(arm=arm, trial=trial)
                results[arm].append(result)
                (path / 'run.json').write_text(json.dumps(dict(result=result, rows=rows, writes=stamps)))
                print(json.dumps(result), flush=True)
        for arm, runs in results.items():
            median = {key: statistics.median(r[key] for r in runs) for key in ('iops', 'p95_us')}
            spread = {key: max(abs(r[key] / value - 1) for r in runs) * 100
                      for key, value in median.items()}
            print(json.dumps(dict(arm=arm, median=median, max_deviation_pct=spread)), flush=True)
    finally:
        if active:
            fixture.command('zpool', 'export', name)
        fixture.command('losetup', '--detach', loop)


def verify(disk, data):
    width = 128 << 10
    with fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, width) as page:
        for at in range(0, SIZE, width):
            assert os.preadv(fd, [page], at) == width and page[:] == data[at:at+width], (disk, at)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('control', type=Path)
    parser.add_argument('control_sha')
    parser.add_argument('candidate', type=Path)
    parser.add_argument('candidate_sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--smoke', action='store_true')
    opts = parser.parse_args()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    for binary, sha in ((opts.control, opts.control_sha), (opts.candidate, opts.candidate_sha)):
        assert fixture.command('sha256sum', binary).split()[0] == sha
    assert shutil.which('zpool')
    work = opts.scratch.resolve()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    work.mkdir(mode=0o700)
    print(opts.control_sha, opts.candidate_sha, fixture.command('uname', '-r'), flush=True)
    compare(opts.control.resolve(), opts.candidate.resolve(), work, 1 if opts.smoke else len(ORDERS))
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
