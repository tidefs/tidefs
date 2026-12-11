# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare existing volume layouts without changing the shipped writer."""
import argparse
from collections import Counter
from contextlib import ExitStack
import errno
import hashlib
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
import time

spec = importlib.util.spec_from_file_location('named_read', Path(__file__).with_name('run.py'))
named = importlib.util.module_from_spec(spec)
spec.loader.exec_module(named)
block = named.block
command = named.command
BLOCK, PACK = 4096, 65536
SIZES = (BLOCK, 128 << 10)
ARMS = ('separate', 'packed', 'zvol')


def seed(disk, data, grain):
    start = time.monotonic_ns()
    with block.direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, grain) as page:
        for at in range(0, len(data), grain):
            page[:] = data[at:at + grain]
            assert os.pwritev(fd, [page], at) == grain
            os.fsync(fd)
    return (time.monotonic_ns() - start) / 1e6


def trace(attach, device, work, data, grain, expect_pairs):
    path = work / f'{grain}.trace'
    positions = {}
    with block.attach(attach, work / f'{grain}-trace.log', trace=path) as disk, \
            block.direct(disk, os.O_RDONLY) as fd:
        for size in SIZES:
            with mmap.mmap(-1, size) as page:
                offsets = (0, BLOCK, 15 * size, len(data) - size) if size == BLOCK else (0, len(data) - size)
                for at in offsets:
                    start = time.time_ns()
                    got = os.preadv(fd, [page], at)
                    end = time.time_ns()
                    assert got == size and page[:] == data[at:at + size], (size, at, got)
                    reads = list(named.member_reads(path, device, [(at, start, end)]))
                    # Check the payload header in either a split record read
                    # or a read that also covers its adjacent receipt.
                    with Path(device).open('rb', buffering=0) as backing:
                        tails = []
                        pairs = 0
                        for _, n, off in reads:
                            if n == grain + 128:
                                tails.append(off)
                            elif n == grain + 224 + 493:
                                receipt = os.pread(backing.fileno(), 104, off + grain + 224)
                                assert receipt[:8] == b'VLOSREC1' and receipt[96:] == b'TFSPRC3\0'
                                tails.append(off + 96)
                                pairs += 1
                        assert len(set(tails)) == max(size // grain, 1), (grain, size, reads)
                        for off in set(tails):
                            header = os.pread(backing.fileno(), 96, off - 96)
                            assert header.startswith(b'VLOSREC1'), header[:8]
                            assert int.from_bytes(header[24:32], 'little') == grain
                    if size == BLOCK and at in (0, BLOCK):
                        positions[at], = set(tails)
                    counts = Counter(n for _, n, _ in reads)
                    if expect_pairs:
                        shape = (grain, size)
                        assert (len(reads), pairs) == {
                            (BLOCK, BLOCK): (6, 1), (BLOCK, 2 * PACK): (101, 0),
                            (PACK, BLOCK): (5, 1), (PACK, 2 * PACK): (6, 2),
                        }[shape], (shape, counts)
                    print(json.dumps(dict(grain=grain, size=size, offset=at,
                                          allocations=len(set(tails)), pairs=pairs, member_calls=len(reads),
                                          member_bytes=sum(n for _, n, _ in reads), read_sizes=counts)), flush=True)
        check_damage(fd, device, data, grain, positions)
    with block.attach(attach, work / f'{grain}-restored.log') as disk, \
            block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, len(data)) as page:
        assert os.preadv(fd, [page], 0) == len(data) and page[:] == data


def check_damage(fd, device, data, grain, positions):
    shared = positions[0] == positions[BLOCK]
    assert shared == (grain == PACK), positions
    at = positions[BLOCK] + (BLOCK if shared else 0)
    with Path(device).open('r+b', buffering=0) as backing, mmap.mmap(-1, BLOCK) as page:
        original = os.pread(backing.fileno(), BLOCK, at)
        assert original == data[BLOCK:2 * BLOCK]
        try:
            assert os.pwrite(backing.fileno(), bytes([original[0] ^ 1]), at) == 1
            os.fsync(backing.fileno())
            for block_at in (0, BLOCK):
                must_fail = shared or block_at == BLOCK
                sentinel = b'\xa7' * BLOCK
                page[:] = sentinel
                try:
                    count = os.preadv(fd, [page], block_at)
                except OSError as error:
                    assert must_fail and error.errno in (errno.EIO, errno.EINVAL), (block_at, error)
                    assert page[:] == sentinel
                else:
                    assert not must_fail and count == BLOCK and page[:] == data[:BLOCK], block_at
        finally:
            assert os.pwrite(backing.fileno(), original[:1], at) == 1
            os.fsync(backing.fileno())
        for block_at in (0, BLOCK):
            assert os.preadv(fd, [page], block_at) == BLOCK and page[:] == data[block_at:block_at + BLOCK]
    print(json.dumps(dict(grain=grain, damaged_block_refused=True,
                          adjacent_block_refused=shared, restored=True)), flush=True)


def run(cli, root, samples, trace_only, expect_pairs):
    tag = hashlib.sha256(os.fsencode(root)).hexdigest()[:12]
    data = random.Random(20261210).randbytes(named.PAYLOAD)
    rng = random.Random(301)
    offsets = {size: [rng.randrange(0, len(data), size) for _ in range(samples)] for size in SIZES}
    with ExitStack() as stack:
        devices = {arm: stack.enter_context(named.loop_device(root / f'{arm}.img'))
                   for arm in (ARMS[:2] if trace_only else ARMS)}
        attaches = {}
        for arm, grain in (('separate', BLOCK), ('packed', PACK)):
            pool = f'tfs{arm}{tag}'
            target = f'{pool}/read'
            member = devices[arm]
            command(cli, 'pool', 'create', pool, '--no-mount', '--devices', member)
            command(cli, 'volume', 'create', target, '--size', str(named.VOLUME), '--devices', member)
            attaches[arm] = [cli, 'block', 'attach', target, '--devices', member, '--queue-depth', '8']
            with block.attach(attaches[arm], root / f'{arm}-seed.log') as disk:
                elapsed = seed(disk, data, grain)
            print(json.dumps(dict(arm=arm, seed_ms=elapsed, syncs=len(data) // grain,
                                  allocated_image_bytes=512 * (root / f'{arm}.img').stat().st_blocks)), flush=True)
            trace(attaches[arm], member, root, data, grain, expect_pairs)

        if trace_only:
            return

        zpool = f'tfsgrain{tag}'
        scan = root / 'zvol-import'
        scan.mkdir()
        (scan / 'vdev').symlink_to(devices['zvol'])
        command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
                '-O', 'mountpoint=none', zpool, devices['zvol'])
        try:
            command('zfs', 'create', '-V', str(named.VOLUME), '-b', str(BLOCK), '-o', 'checksum=on',
                    '-o', 'compression=off', '-o', 'primarycache=all', '-o', 'sync=standard', f'{zpool}/read')
            elapsed = seed(named.zvol_wait(zpool), data, BLOCK)
            command('zpool', 'sync', zpool)
            print(json.dumps(dict(arm='zvol', seed_ms=elapsed, syncs=len(data) // BLOCK,
                                  allocated_image_bytes=512 * (root / 'zvol.img').stat().st_blocks)), flush=True)
        finally:
            command('zpool', 'export', zpool)

        rows = {size: {arm: [] for arm in ARMS} for size in SIZES}
        orders = (ARMS, ARMS[1:] + ARMS[:1], ARMS[2:] + ARMS[:2])
        for trial, order in enumerate(orders + tuple(row[::-1] for row in orders), 1):
            for arm in order:
                ctx = (named.reopened_zvol(zpool, scan) if arm == 'zvol' else
                       block.attach(attaches[arm], root / f'{arm}-{trial}.log'))
                with ctx as disk:
                    for size in SIZES:
                        row = block.measure(disk, data, size, offsets[size])
                        rows[size][arm].append(row)
                        print(json.dumps(dict(arm=arm, trial=trial, size=size, **row)), flush=True)
        for size, by_arm in rows.items():
            print(json.dumps(dict(summary_size=size)), flush=True)
            report = {arm: (median, spread) for arm, median, spread in named.summaries(by_arm)}
            zvol, noise = report['zvol']
            for arm in ('separate', 'packed'):
                observed, spread = report[arm]
                stable = max(*noise.values(), *spread.values()) <= 5
                print(json.dumps(dict(arm=arm, size=size, stable=stable,
                                      iops_ratio=observed['iops'] / zvol['iops'],
                                      p95_ratio=observed['p95_ms'] / zvol['p95_ms'])), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--samples', type=int, default=8192)
    parser.add_argument('--trace-only', action='store_true', help='check read counts and integrity without timing')
    parser.add_argument('--expect-pairs', action='store_true', help='require the coalesced standalone read counts')
    opts = parser.parse_args()
    if not 256 <= opts.samples <= 65536:
        parser.error('--samples must be between 256 and 65536')
    cli = opts.cli.resolve(strict=True)
    root = opts.scratch.resolve()
    assert os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and not block.ublk_present()
    assert not list(Path('/sys/class/ublk-char').iterdir()) and 'LD_PRELOAD' not in os.environ
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', root.parent) == 'ext4'
    stat = os.statvfs(root.parent)
    assert stat.f_bavail * stat.f_frsize >= 3 * named.MEMBER
    assert command('sha256sum', cli).split()[0] == opts.sha256
    root.mkdir(mode=0o700)
    print(opts.sha256, command('uname', '-r'), sep='\n', flush=True)
    if not opts.trace_only:
        print(command('zfs', 'version'), flush=True)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    run(cli, root, opts.samples, opts.trace_only, opts.expect_pairs)
    assert not block.ublk_present() and not list(Path('/sys/class/ublk-char').iterdir())
    for image in root.glob('*.img'):
        assert not command('losetup', '-j', image)


if __name__ == '__main__':
    main()
