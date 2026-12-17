# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Time standalone export, including busy refusal and fresh exact attachment."""
import argparse
import contextlib
import hashlib
import json
import mmap
import os
from pathlib import Path
import random
import re
import subprocess as sp
import time

from writes import PAGE, VOLUME, block, check_volume, command, expected, member_io, seed
from run import loop_device


@contextlib.contextmanager
def carrier(cli, target, member, log):
    existing = block.ublk_devices()
    with log.open('xb') as output:
        owner = sp.Popen([cli, 'block', 'attach', target, '--devices', member],
                         stdin=sp.DEVNULL, stdout=output, stderr=sp.STDOUT)
    try:
        def ready():
            lines = log.read_text()
            assert owner.poll() is None, lines
            match = re.search(r'^tidefs ublk carrier: serving (/dev/ublkb\d+)$', lines, re.M)
            if match and Path(match[1]).is_block_device():
                return Path(match[1])

        disk = block.wait_for(ready, log.read_text)
        assert disk.name not in existing and block.ublk_devices() == existing | {disk.name}
        yield owner, disk
    finally:
        if owner.poll() is None:
            owner.terminate()
            try:
                owner.wait(timeout=10)
            except sp.TimeoutExpired:
                owner.kill()
                owner.wait(timeout=10)
        block.wait_for(lambda: block.ublk_devices() == existing, log.read_text)


def export(cli, pool, busy=False):
    start = time.perf_counter_ns()
    reply = sp.run([cli, 'pool', 'export', pool], capture_output=True, text=True, timeout=15)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    detail = reply.stdout + reply.stderr
    if busy:
        assert reply.returncode != 0 and ('busy' in detail.lower() or 'os error 16' in detail), detail
    else:
        assert reply.returncode == 0, detail
    return elapsed


def run(cli, work, rows):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    pool = 'twake' + hashlib.sha256(os.fsencode(work)).hexdigest()[:10]
    target = f'{pool}/vol'
    rng = random.Random(104)
    first, guard = rng.randbytes(PAGE), rng.randbytes(PAGE)
    with loop_device(work / 'member.img', settle=Path('/run/udev/control').is_socket()) as member:
        command(cli, 'pool', 'create', pool, '--no-mount', '--devices', member)
        command(cli, 'volume', 'create', target, '--size', str(VOLUME), '--devices', member)
        prior_seq = None
        for i in range(rows + 1):
            log = work / f'attach-{i}.log'
            with carrier(cli, target, member, log) as (owner, disk):
                seq = Path('/sys/class/block', disk.name, 'diskseq')
                incarnation = seq.read_text()
                assert incarnation != prior_seq
                prior_seq = incarnation
                if i == 0:
                    seed(disk, first, guard)
                digest = check_volume(disk, expected(first, guard))
                if i == rows:
                    export(cli, pool)
                    assert owner.wait(timeout=10) == 0, log.read_text()
                    print('FRESH-EXACT', digest, flush=True)
                    break
                with block.direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, PAGE) as page:
                    busy_ms = export(cli, pool, busy=True)
                    assert owner.poll() is None and seq.read_text() == incarnation
                    assert os.preadv(fd, [page], 0) == PAGE and page[:] == first
                    first = rng.randbytes(PAGE)
                    page[:] = first
                    assert os.pwrite(fd, page, 0) == PAGE
                    os.fsync(fd)
                before = member_io(member)
                start = time.perf_counter_ns()
                export_ms = export(cli, pool)
                assert owner.wait(timeout=10) == 0, log.read_text()
                joined_ms = (time.perf_counter_ns() - start) / 1e6
                assert not seq.exists() and 'backend flush complete' in log.read_text(), log.read_text()
                flushes = member_io(member)['flushes'] - before['flushes']
                assert flushes > 0
                print(json.dumps(dict(row=i, busy_ms=busy_ms, export_ms=export_ms,
                                      joined_ms=joined_ms, flushes=flushes)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path, help='fresh, empty directory on the test VM')
    parser.add_argument('--rows', type=int, default=3)
    args = parser.parse_args()
    if not __debug__:
        parser.error('run without -O: assertions perform and verify block I/O')
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    assert args.rows > 0 and not any(args.scratch.iterdir())
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.rows)
