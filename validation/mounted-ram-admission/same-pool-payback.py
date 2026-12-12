#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare inode retention alone with added payload retention on one Pool."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import mmap
import os
from pathlib import Path
import subprocess
import tempfile
import time

from compare import (READS, WRITES, cpu_ticks, offered_wait, p95, read_one,
                     trace_origin, trace_reads, write_wave)
from run import Pool, configure, mounted, require_private_runtime

CLI_SHA256 = '1dfe06a7b7665193a08063123acac8001a0c8e5bd621425d67a691309deaa0df'


class StatusPool(Pool):
    def mount(self, phase, read_only=False):
        # This private build predates the public --foreground option.
        assert self.owner is None and not mounted(self.mnt)
        args = [self.cli, 'pool', 'import', self.name, '--foreground-owner',
                '--mountpoint', self.mnt, '--devices', self.member]
        if read_only:
            args.append('--read-only')
        log = self.row / f'{phase}.log'
        with log.open('xb') as out:
            self.owner = subprocess.Popen(args, env=self.env, stdout=out,
                                          stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and self.owner.poll() is None:
            if mounted(self.mnt):
                self.ctl('pool', 'status', self.name, '--json')
                return
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def ctl(self, *args):
        if args != ('pool', 'status', self.name, '--json'):
            return super().ctl(*args)
        # A diagnostic status observation does not add offered work.
        deadline = time.monotonic() + 8
        while True:
            result = subprocess.run([self.cli, *args], env=self.env, text=True,
                                    capture_output=True, timeout=5)
            if result.returncode == 0:
                return result.stdout
            refusal = json.loads(result.stdout)
            assert refusal.get('kind') == 'owner_busy' and refusal.get('retryable') is True, refusal
            assert time.monotonic() < deadline, refusal
            time.sleep(.075)


def arm(cli, row, retained, traced, interval):
    pool = StatusPool(cli, row, b'r')
    pool.env.pop('TIDEFS_QA_BYPASS_PAYLOAD', None)
    if not retained:
        pool.env['TIDEFS_QA_BYPASS_PAYLOAD'] = '1'
    slot = configure('one')
    try:
        pool.seed()
        pool.mount('prepare')
        target = pool.mnt / 'writer'
        with target.open('xb', buffering=0) as writer:
            assert writer.write(b'w' * 4096) == 4096
            os.fsync(writer.fileno())
        pool.export()

        pool.mount('wave')
        with (pool.file.open('rb', buffering=0) as reader,
              target.open('r+b', buffering=0) as writer,
              mmap.mmap(reader.fileno(), len(pool.payload), access=mmap.ACCESS_COPY) as mapping):
            fill = read_one(reader.fileno(), mapping, pool.payload)
            pool.assert_status('reserved', retained)
            with trace_origin(pool, traced), ThreadPoolExecutor(max_workers=1) as threads:
                ticks, steal = cpu_ticks()
                start = time.monotonic_ns() + 100_000_000
                pending = threads.submit(write_wave, writer.fileno(), start, interval)
                reads = [read_one(reader.fileno(), mapping, pool.payload,
                                  start + i * (interval // 2)) for i in range(READS)]
                writes = pending.result(timeout=30)
                end_ticks, end_steal = cpu_ticks()
        pool.assert_status('reserved', retained)
        teardown = time.monotonic_ns()
        pool.kill()
        teardown_ns = time.monotonic_ns() - teardown
        pool.mount('reopen', read_only=True)
        opts = subprocess.check_output(['findmnt', '-rn', '-o', 'OPTIONS', '-M', pool.mnt],
                                       text=True, timeout=5).strip().split(',')
        assert 'ro' in opts, opts
        assert target.read_bytes() == bytes([WRITES]) * 4096
        assert pool.file.read_bytes() == pool.payload
        pool.export()
        pool.member.unlink()
        preads, fuse_reads, _ = trace_reads(pool) if traced else (None, None, None)
        if traced:
            assert fuse_reads == READS, (preads, fuse_reads)
        read_wait = offered_wait(reads, start, interval // 2)
        write_wait = offered_wait(writes, start, interval)
        windows = []
        for i in range(2):
            r = read_wait[i * (READS // 2):(i + 1) * (READS // 2)]
            w = write_wait[i * (WRITES // 2):(i + 1) * (WRITES // 2)]
            windows.append(dict(read_p95_ns=p95(r), write_p95_ns=p95(w),
                                read_wait_ns=sum(r), write_wait_ns=sum(w),
                                missed_reads=sum(ns > interval // 2 for ns in r),
                                missed_writes=sum(ns > interval for ns in w)))
        return dict(retained=retained, traced=traced, windows=windows,
                    fill_ns=fill[1] - fill[0], teardown_ns=teardown_ns,
                    wave_ns=max(reads[-1][1], writes[-1][1]) - start,
                    overlaps=sum(any(lo < stop and begin < hi for lo, hi in writes)
                                 for begin, stop in reads),
                    steal_pct=100 * (end_steal - steal) / (end_ticks - ticks),
                    origin_preads=preads, fuse_reads=fuse_reads, exact_reopen=True)
    finally:
        pool.close()
        for item in slot.iterdir():
            item.unlink()
        slot.rmdir()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--pairs', type=int, choices=range(1, 5), default=4)
    parser.add_argument('--trace', action='store_true')
    opts = parser.parse_args()
    require_private_runtime()
    cli = opts.cli.resolve(strict=True)
    with cli.open('rb') as binary:
        assert hashlib.file_digest(binary, 'sha256').hexdigest() == CLI_SHA256
    work = Path(tempfile.mkdtemp(prefix='same-pool-payback-', dir=opts.scratch.resolve(strict=True)))
    interval = 600_000_000
    print(json.dumps(dict(fixture=str(work), interval_ns=interval, read_count=READS, write_count=WRITES)), flush=True)
    for pair in range(opts.pairs):
        for retained in ((False, True) if pair % 2 == 0 else (True, False)):
            result = arm(cli, work / f'{pair}-{retained}', retained, opts.trace, interval)
            print(json.dumps(dict(pair=pair, **result)), flush=True)


if __name__ == '__main__':
    main()
