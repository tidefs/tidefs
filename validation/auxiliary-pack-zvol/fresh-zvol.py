# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a fresh canonical pack and member with a reopened zvol."""
import argparse
import contextlib
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import statistics
import time

spec = importlib.util.spec_from_file_location('pack_payback', Path(__file__).with_name('payback.py'))
payback = importlib.util.module_from_spec(spec)
spec.loader.exec_module(payback)
block = payback.fixture
REQUEST = payback.SIZE
ORDERS = (
    ('member', 'pack', 'zvol'), ('pack', 'zvol', 'member'), ('zvol', 'member', 'pack'),
    ('zvol', 'pack', 'member'), ('member', 'zvol', 'pack'), ('pack', 'member', 'zvol'),
)


@contextlib.contextmanager
def reference(work, data, zvol_id):
    image = work / 'zvol.img'
    with image.open('xb') as f:
        f.truncate(128 << 20)
    loop = block.command('losetup', '--find', '--show', image)
    pool = 'tfs_fresh_' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    volume = f'{pool}/read'
    scan = work / 'scan'
    scan.mkdir()
    (scan / 'vdev').symlink_to(loop)

    def locate():
        if zvol_id is None:
            path = Path('/dev/zvol', pool, 'read')
            return path if path.is_block_device() else None
        for path in Path('/dev').glob('zd*'):
            if path.name[2:].isdigit() and path.is_block_device() and block.command(zvol_id, path) == volume:
                return path
        return None

    def device():
        return block.wait_for(locate, lambda: f'no zvol device for {volume}')

    @contextlib.contextmanager
    def reopen():
        block.command('zpool', 'import', '-N', '-o', 'cachefile=none', '-d', scan, pool)
        try:
            yield device()
        finally:
            block.command('zpool', 'export', pool)

    try:
        block.command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
                      '-O', 'mountpoint=none', pool, loop)
        try:
            block.command('zfs', 'create', '-V', str(len(data)), '-b', '4096', '-o', 'compression=off',
                          '-o', 'checksum=on', '-o', 'primarycache=all', '-o', 'sync=standard', volume)
            block.seed(device(), data)
            block.command('zpool', 'sync', pool)
        finally:
            block.command('zpool', 'export', pool)
        yield reopen
    finally:
        block.command('losetup', '--detach', loop)
        block.wait_for(lambda: not block.command('losetup', '-j', image), lambda: f'loop still attached: {image}')


def measure(work, mode, start, data, paced, sustained, log, packs):
    before = block.cpu()
    begin = time.monotonic_ns()
    with start() as disk:
        ready = time.monotonic_ns()
        rows = payback.reads(disk, data, paced)
        paced_done = time.monotonic_ns()
        # The paced phase already read this working set. Measure additional
        # sustained reads separately, with the same warm pass in every arm.
        if mode == 'pack':
            block.wait_for_packs(packs, log, len(data))
        late = block.measure(disk, data, REQUEST, sustained)
        closing = time.monotonic_ns()
    closed = time.monotonic_ns()
    assert not list(packs.iterdir()), 'clean detach leaked pack files'
    pack_stats = {}
    if mode == 'pack':
        report = log.read_text()
        counts = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* error=None$', report, re.M)
        expected = block.frame_reads(REQUEST, range(0, len(data), REQUEST)) + block.frame_reads(REQUEST, sustained)
        assert counts and int(counts[1]) >= expected, report
        pack_stats['frame_hits'] = int(counts[1])
    delta = [y - x for x, y in zip(before, block.cpu())]
    result = dict(arm=mode, ready_ms=(ready - begin) / 1e6, drain_ms=(closed - closing) / 1e6,
                  paced_ms=(paced_done - ready) / 1e6, steal_pct=100 * delta[7] / max(1, sum(delta)),
                  windows=[payback.totals(rows[i:i + payback.WINDOW]) for i in range(0, len(rows), payback.WINDOW)],
                  sustained=late, **pack_stats)
    (work / f'{mode}.json').write_text(json.dumps(dict(result, rows=rows)))
    return result


def summarize(results):
    def extract(row):
        return dict(iops=row['sustained']['iops'], p95_ms=row['sustained']['p95_ms'],
                    early_p95_a_ms=row['windows'][0]['p95_ns'] / 1e6,
                    early_p95_b_ms=row['windows'][1]['p95_ns'] / 1e6,
                    early_wait_ms=sum(w['wait_ns'] for w in row['windows']) / 1e6)

    summary = {}
    for arm, rows in results.items():
        metrics = list(map(extract, rows))
        median = {key: statistics.median(r[key] for r in metrics) for key in metrics[0]}
        deviation = {key: max(abs(r[key] / value - 1) for r in metrics) * 100 for key, value in median.items()}
        summary[arm] = dict(median=median, max_deviation_pct=deviation)
    stable = all(r['max_deviation_pct'][k] <= 5 for r in summary.values() for k in ('iops', 'p95_ms'))
    ref = summary['zvol']['median']
    pack = summary['pack']['median']
    print(json.dumps(dict(summary=summary, stable_sustained=stable,
                          packed_vs_zvol=dict(iops=pack['iops'] / ref['iops'], p95=pack['p95_ms'] / ref['p95_ms']))),
          flush=True)


def run(cli, work, samples, zvol_id):
    _, packs, args, data = block.fixture(cli, work, False)
    print(json.dumps(dict(seed_sha256=hashlib.sha256(data).hexdigest(), working_bytes=len(data), request=REQUEST,
                          period_ns=payback.PERIOD_NS, paced_reads=2 * payback.WINDOW, samples=samples, orders=ORDERS)),
          flush=True)
    results = {arm: [] for arm in ORDERS[0]}
    with reference(work, data, zvol_id) as reopen:
        for trial, order in enumerate(ORDERS, 1):
            directory = work / str(trial)
            directory.mkdir()
            rng = random.Random(901 + trial)
            paced = [rng.randrange(0, len(data), REQUEST) for _ in range(2 * payback.WINDOW)]
            sustained = [rng.randrange(0, len(data), REQUEST) for _ in range(samples)]
            for mode in order:
                log = directory / f'{mode}.log'
                def attach():
                    return block.attach(args, log, packs if mode == 'pack' else None)
                result = measure(directory, mode, reopen if mode == 'zvol' else attach, data, paced, sustained, log, packs)
                results[mode].append(result)
                print(json.dumps(dict(result, trial=trial)), flush=True)
        with reopen() as disk:
            payback.reads(disk, data, range(0, len(data), REQUEST))
    with block.attach(args, work / 'reopen.log') as disk:
        payback.reads(disk, data, range(0, len(data), REQUEST))
    summarize(results)
    print('PASS: all measured reads and both post-trial reopens exact; both carriers drained', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--samples', type=int, default=8192)
    parser.add_argument('--zvol-id', type=Path, help='identify the zvol without udev')
    args = parser.parse_args()
    assert args.samples > 0
    cli = args.cli.resolve(strict=True)
    work = args.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not block.ublk_present()
    assert block.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert block.command('sha256sum', cli).split()[0] == args.sha
    zvol_id = args.zvol_id.resolve(strict=True) if args.zvol_id else None
    work.mkdir(mode=0o700)
    print(args.sha, block.command('uname', '-r'), block.command('zfs', 'version'), flush=True)
    run(cli, work, args.samples, zvol_id)


if __name__ == '__main__':
    main()
