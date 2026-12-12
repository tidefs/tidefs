# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare exact canonical member reads with and without a bounded body span."""
import argparse
import contextlib
import hashlib
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
import time

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


def count_reads(trace, member, start, end):
    reads = []
    for line in trace.read_text().splitlines():
        match = fixture.TRACE_EVENT.fullmatch(line)
        if not match:
            continue  # A resumed call outside the request may lack its arguments.
        seconds, fraction, syscall = match.groups()
        if not start <= int(seconds) * 10**9 + int(fraction.ljust(9, '0')) <= end:
            continue
        match = fixture.PREAD.fullmatch(syscall)
        if match and match[1] == str(member):
            assert match[2] == match[4], line
            reads.append((int(match[3]), int(match[4])))
    assert reads
    return reads


def trace_request(args, work, member, data, name, size, expect_span):
    trace = work / f'{name}.trace'
    with fixture.attach(args, work / f'{name}.log', trace=trace) as disk:
        with fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as buf:
            start = time.time_ns()
            assert os.preadv(fd, [buf], 0) == size
            end = time.time_ns()
            assert buf[:] == data[:size]
    reads = count_reads(trace, member, start, end)
    widths = [length for _, length in reads if length >= 3 * fixture.BLOCK]
    assert bool(widths) == expect_span and all(n <= 8 * fixture.BLOCK for n in widths), reads
    print(json.dumps(dict(case=name, calls=len(reads), bytes=sum(n for _, n in reads), spans=widths)), flush=True)
    return reads


def fault_requests(arms, work, member, data, shim, first_span):
    size = 128 * 1024
    for mode in ('short', 'eio'):
        log = work / f'{mode}.log'
        inject = ('-E', f'LD_PRELOAD={shim}', '-E', f'TIDEFS_TEST_MEMBER_SPAN_PATH={member}',
                  '-E', f'TIDEFS_TEST_MEMBER_SPAN_FAULT={mode}')
        trace = work / f'{mode}.trace'
        with fixture.attach(arms['span'], log, trace=trace, short_root=inject) as disk:
            with fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as buf:
                before = log.read_text().count('injected member body span fault')
                assert os.preadv(fd, [buf], 0) == size and buf[:] == data[:size]
                assert log.read_text().count('injected member body span fault') == before + 1
    at = first_span + 3 * fixture.BLOCK + 64
    for mode, command in arms.items():
        with member.open('r+b', buffering=0) as backing:
            original = os.pread(backing.fileno(), 1, at)
            with fixture.attach(command, work / f'{mode}-damage.log', expect_fenced=True) as disk:
                with fixture.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as buf:
                    assert os.pwrite(backing.fileno(), bytes([original[0] ^ 1]), at) == 1
                    try:
                        fixture.expect_io_error(fd, buf)
                    finally:
                        assert os.pwrite(backing.fileno(), original, at) == 1
                    fixture.expect_io_error(fd, buf)
        with fixture.attach(command, work / f'{mode}-restored.log') as disk:
            fixture.measure(disk, data, size, (0,), warm_offsets=())
    print('short and EIO spans retried exactly; damaged frame refused; fresh reopen exact', flush=True)


def compare(control, candidate, shim, work):
    member, _, args, data = fixture.fixture(control, work, False)
    arms = {'control': args, 'span': [candidate, *args[1:]]}
    for size in fixture.READ_SIZES:
        prior = trace_request(args, work, member, data, f'control-{size}', size, False)
        next_ = trace_request(arms['span'], work, member, data, f'span-{size}', size, size > 4096)
        assert sum(n for _, n in prior) == sum(n for _, n in next_)
        assert len(next_) < len(prior) if size > 4096 else next_ == prior
    first_span = next(at for at, n in next_ if n >= 3 * fixture.BLOCK)
    fault_requests(arms, work, member, data, shim, first_span)
    compare_zvol(arms, work, data)


def compare_zvol(arms, work, data):
    image = work / 'zvol.img'
    with image.open('xb') as f:
        f.truncate(128 << 20)
    loop = fixture.command('losetup', '--find', '--show', image)
    name = 'tidefs_span_' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    active = False
    try:
        fixture.command('zpool', 'create', '-o', 'ashift=12', '-O', 'mountpoint=none', name, loop)
        active = True
        fixture.command('zfs', 'create', '-V', str(len(data)), '-b', '4096', '-o', 'compression=off',
                        '-o', 'checksum=on', '-o', 'primarycache=all', '-o', 'sync=standard', f'{name}/read')
        zvol = Path('/dev/zvol', name, 'read')
        fixture.wait_for(zvol.is_block_device, lambda: f'no zvol device at {zvol}')
        fixture.seed(zvol, data)
        fixture.command('zpool', 'sync', name)
        orders = (('control', 'span', 'zvol'), ('span', 'zvol', 'control'), ('zvol', 'control', 'span'))
        for trial, order in enumerate(orders, 1):
            for arm in order:
                device = (contextlib.nullcontext(zvol) if arm == 'zvol' else
                          fixture.attach(arms[arm], work / f'{arm}-timed-{trial}.log'))
                with device as disk:
                    for size in fixture.READ_SIZES:
                        rng = random.Random(301 + size)
                        offsets = [rng.randrange(0, len(data), size) for _ in range(4096)]
                        result = fixture.measure(disk, data, size, offsets)
                        print(json.dumps(dict(trial=trial, arm=arm, size=size, **result)), flush=True)
    finally:
        if active:
            fixture.command('zpool', 'export', name)
        fixture.command('losetup', '--detach', loop)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('control', 'candidate', 'shim', 'scratch'):
        parser.add_argument(name, type=Path)
    opts = parser.parse_args()
    paths = [p.resolve(strict=True) for p in (opts.control, opts.candidate, opts.shim)]
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    print(fixture.command('sha256sum', *paths), flush=True)
    work.mkdir(mode=0o700)
    compare(*paths, work)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
