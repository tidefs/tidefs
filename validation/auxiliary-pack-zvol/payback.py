# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a fresh auxiliary pack with member-only service through clean drain."""
import argparse
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
import re
import time

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)

SIZE = 128 * 1024
WINDOW = 1024
PERIOD_NS = 1_500_000


def reads(disk, data, offsets, *, intervals=None):
    with fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, SIZE) as page:
        start = time.monotonic_ns()
        rows = []
        for i, at in enumerate(offsets):
            offered = start + i * PERIOD_NS
            remaining = offered - time.monotonic_ns()
            if remaining > 0:
                time.sleep(remaining / 1e9)
            dispatched = time.monotonic_ns()
            trace_start = time.time_ns() if intervals is not None else None
            count = os.preadv(fd, [page], at)
            if intervals is not None:
                intervals.append((trace_start, time.time_ns()))
            finished = time.monotonic_ns()
            assert count == SIZE and page[:] == data[at:at + SIZE], (disk, at, count)
            rows.append((finished - offered, finished - dispatched))
        return rows


def totals(rows):
    offered = sorted(r[0] for r in rows)
    service = sorted(r[1] for r in rows)
    p95 = (95 * len(rows) + 99) // 100 - 1
    return dict(wait_ns=sum(offered), p95_ns=offered[p95], service_p95_ns=service[p95],
                missed=sum(ns > PERIOD_NS for ns in offered), exact=len(rows))


def arm(args, work, mode, packs, data, offsets):
    assert not list(packs.iterdir())
    log = work / f'{mode}.log'
    before = fixture.cpu()
    attach = time.monotonic_ns()
    with fixture.attach(args, log, packs if mode == 'pack' else None) as disk:
        ready = time.monotonic_ns()
        # Do not wait for pack names or warm either serving route.
        rows = reads(disk, data, offsets)
        drain = time.monotonic_ns()
    closed = time.monotonic_ns()
    after = fixture.cpu()
    assert not list(packs.iterdir()), 'clean detach leaked pack files'
    report = log.read_text()
    stats = re.search(r'^auxiliary pack reads=(\d+) fallbacks=(\d+) .* error=None$', report, re.M)
    if mode == 'pack':
        assert stats and int(stats[1]) > 0, report
    delta = [y - x for x, y in zip(before, after)]
    result = dict(arm=mode, attach_ns=ready - attach, drain_ns=closed - drain,
                  lifecycle_ns=closed - attach, steal_pct=100 * delta[7] / max(1, sum(delta)),
                  hits=int(stats[1]) if stats else 0, fallbacks=int(stats[2]) if stats else 0,
                  windows=[totals(rows[i:i + WINDOW]) for i in range(0, len(rows), WINDOW)])
    (work / f'{mode}.json').write_text(json.dumps(dict(result, rows=rows)))
    print(json.dumps(result), flush=True)
    return result


def compare(cli, work):
    for i, order in enumerate((('member', 'pack'), ('pack', 'member')) * 2, 1):
        trial = work / f'pair-{i}'
        trial.mkdir(mode=0o700)
        _, packs, args, data = fixture.fixture(cli, trial, False)
        rng = random.Random(901 + i)
        offsets = [rng.randrange(0, len(data), SIZE) for _ in range(2 * WINDOW)]
        print(json.dumps(dict(pair=i, order=order)), flush=True)
        results = {mode: arm(args, trial, mode, packs, data, offsets) for mode in order}
        member, pack = results['member'], results['pack']
        with fixture.attach(args, trial / 'reopen.log') as disk:
            assert len(reads(disk, data, range(0, len(data), SIZE))) == len(data) // SIZE
        print(json.dumps(dict(pair=i, reopen_exact=len(data),
              saved_wait_ns=[m['wait_ns'] - p['wait_ns'] for m, p in zip(member['windows'], pack['windows'])],
              p95_not_worse=[m['p95_ns'] >= p['p95_ns'] for m, p in zip(member['windows'], pack['windows'])],
              lifecycle_saved_ns=member['lifecycle_ns'] - pack['lifecycle_ns'])), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    opts = parser.parse_args()
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), flush=True)
    compare(cli, work)


if __name__ == '__main__':
    main()
