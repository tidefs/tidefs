# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare exact direct reads on a named volume and clone under one Pool owner."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
from subprocess import DEVNULL, Popen, TimeoutExpired, run as subprocess_run
from threading import Barrier
import time

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)

block = fixture.block
command = fixture.command
REQUEST = fixture.REQUEST
DATASETS = ('read', 'clone')


@contextmanager
def named_devices(cli, pool, member, work, tag, count):
    attach = [cli, 'block', 'attach', f'{pool}/read', '--devices', member, '--queue-depth', '8']
    with block.attach(attach, work / f'{tag}-owner.log', with_pid=True) as (base, pid):
        if count == 1:
            yield (base,), pid
            return
        seq_path = Path('/sys/class/block', base.name, 'diskseq')
        seq = seq_path.read_text()
        target = f'{pool}/clone'
        log = work / f'{tag}-attach.log'
        with log.open('xb') as fd:
            client = Popen([cli, 'block', 'attach', target, '--queue-depth', '8'],
                           stdin=DEVNULL, stdout=fd, stderr=fd)

        def clone_device():
            assert client.poll() is None, log.read_text()
            reply = subprocess_run([cli, 'pool', 'status', pool, '--json'],
                                   capture_output=True, text=True, timeout=5)
            if reply.returncode == 1:
                state = json.loads(reply.stdout)
                assert state.get('kind') == 'owner_busy' and state.get('retryable') is True, reply
                return None
            reply.check_returncode()
            state = json.loads(reply.stdout)
            for row in state.get('block_attachments', []):
                if row['volume'] == 'clone' and row['device']:
                    disk = Path(row['device'])
                    if disk.is_block_device():
                        assert disk != base and seq_path.read_text() == seq
                        assert Path(f'/proc/{pid}/exe').resolve() == cli
                        return disk
            return None

        try:
            clone = block.wait_for(clone_device, log.read_text)
            yield (base, clone), pid
            command(cli, 'volume', 'detach', target)
            assert client.wait(timeout=30) == 0, log.read_text()
            block.wait_for(lambda: block.ublk_devices() == {base.name}, log.read_text)
            assert seq_path.read_text() == seq
        finally:
            if client.poll() is None:
                client.terminate()
                try:
                    client.wait(timeout=30)
                except TimeoutExpired:
                    client.kill()
                    client.wait(timeout=10)


def zvol_device(pool, name, zvol_id):
    if zvol_id is None:
        path = Path('/dev/zvol', pool, name)
        return block.wait_for(lambda: path if path.is_block_device() else None,
                              lambda: f'no zvol device at {path}')

    def locate():
        for path in Path('/dev').glob('zd*'):
            if path.name[2:].isdigit() and path.is_block_device():
                if command(zvol_id, path) == f'{pool}/{name}':
                    return path
        return None

    return block.wait_for(locate, lambda: f'no zvol device identified as {pool}/{name}')


@contextmanager
def zvol_devices(pool, scan, count, zvol_id):
    command('zpool', 'import', '-N', '-o', 'cachefile=none', '-d', scan, pool)
    try:
        yield tuple(zvol_device(pool, name, zvol_id) for name in DATASETS[:count])
    finally:
        command('zpool', 'export', pool)


def write_first(disk, data):
    with block.direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, REQUEST) as page:
        page[:] = data[:REQUEST]
        assert os.pwritev(fd, [page], 0) == REQUEST
        os.fsync(fd)


def measure(disks, payloads, samples):
    before = None
    begin = None

    def start_trials():
        nonlocal before, begin
        before = block.cpu()
        begin = time.monotonic_ns()

    ready = Barrier(len(disks), action=start_trials, timeout=30)

    def reader(index, disk):
        data = payloads[index]
        rng = random.Random(301 + index)
        offsets = [rng.randrange(0, len(data), REQUEST) for _ in range(samples - 1)]
        with block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, REQUEST) as page:
            def read(at):
                start = time.monotonic_ns()
                size = os.preadv(fd, [page], at)
                elapsed = time.monotonic_ns() - start
                assert size == REQUEST and page[:] == data[at:at + REQUEST], (disk, at, size)
                return elapsed

            for at in range(0, len(data), REQUEST):
                read(at)
            ready.wait()
            times = [read(0)]
            times.extend(read(at) for at in offsets)
            end = time.monotonic_ns()
        times.sort()
        return end, times[(samples * 95 + 99) // 100 - 1] / 1e6

    with ThreadPoolExecutor(max_workers=len(disks)) as threads:
        jobs = [threads.submit(reader, i, disk) for i, disk in enumerate(disks)]
        rows = [job.result() for job in jobs]
    delta = [a - b for a, b in zip(block.cpu(), before)]
    done = max(end for end, _ in rows)
    return dict(iops=samples * len(disks) * 1e9 / (done - begin),
                p95_ms=max(p95 for _, p95 in rows), per_reader_p95_ms=[p95 for _, p95 in rows],
                steal_pct=100 * delta[7] / max(1, sum(delta)), exact=samples * len(disks))


def working_set():
    original = random.Random(20261210).randbytes(fixture.PAYLOAD)
    revised = bytes(b ^ 0xff for b in original[:REQUEST]) + original[REQUEST:]
    return revised, original


def seed_named(cli, pool, named, work, revised, original):
    snapshot = f'{pool}/read@saved'
    members = ('--devices', named)
    command(cli, 'pool', 'create', pool, '--no-mount', *members)
    command(cli, 'volume', 'create', f'{pool}/read', '--size', str(fixture.VOLUME), *members)
    with named_devices(cli, pool, named, work, 'seed', 1) as ((disk,), _):
        block.seed(disk, original)
    command(cli, 'snapshot', 'create', snapshot, *members)
    command(cli, 'snapshot', 'clone', 'create', f'{pool}/clone', snapshot, *members)
    with named_devices(cli, pool, named, work, 'diverge', 1) as ((disk,), _):
        write_first(disk, revised)


def run(cli, work, samples, zvol_id):
    suffix = hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    pool, ref = f'tfsnamed{suffix}', f'tfsref{suffix}'
    revised, original = working_set()
    print(json.dumps(dict(samples_per_reader=samples, request=REQUEST, working_bytes=len(original),
                          volume_bytes=fixture.VOLUME, loop_bytes=fixture.MEMBER, order=fixture.ORDERS,
                          base_sha256=hashlib.sha256(revised).hexdigest(),
                          clone_sha256=hashlib.sha256(original).hexdigest())), flush=True)
    results = {count: {'zvol': [], 'named': []} for count in (1, 2)}
    settle = zvol_id is None
    with (fixture.loop_device(work / 'named.img', settle=settle) as named,
          fixture.loop_device(work / 'zvol.img', settle=settle) as zfs):
        seed_named(cli, pool, named, work, revised, original)

        scan = work / 'zvol-import'
        scan.mkdir()
        (scan / 'vdev').symlink_to(zfs)
        command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
                '-O', 'mountpoint=none', ref, zfs)
        try:
            vol = f'{ref}/read'
            command('zfs', 'create', '-s', '-V', str(fixture.VOLUME), '-b', str(REQUEST),
                    '-o', 'checksum=on', '-o', 'compression=off', '-o', 'primarycache=all',
                    '-o', 'dedup=off', '-o', 'sync=standard', vol)
            base = zvol_device(ref, 'read', zvol_id)
            block.seed(base, original)
            command('zfs', 'snapshot', f'{vol}@saved')
            command('zfs', 'clone', f'{vol}@saved', f'{ref}/clone')
            write_first(base, revised)
            command('zpool', 'sync', ref)
        finally:
            command('zpool', 'export', ref)

        for trial, order in enumerate(fixture.ORDERS, 1):
            for count in ((1, 2) if trial % 2 else (2, 1)):
                for arm in order:
                    if arm == 'named':
                        carrier = named_devices(cli, pool, named, work, f'named-{count}-{trial}', count)
                        member = named
                    else:
                        carrier = zvol_devices(ref, scan, count, zvol_id)
                        member = zfs
                    with carrier as attached:
                        disks = attached[0] if arm == 'named' else attached
                        assert len(set(disks)) == count
                        before = fixture.loop_reads(member)
                        row = measure(disks, (revised, original), samples)
                        after = fixture.loop_reads(member)
                    row.update(loop_reads_including_warmup=after[0] - before[0],
                               loop_read_bytes_including_warmup=after[1] - before[1])
                    results[count][arm].append(row)
                    print(json.dumps(dict(row, arm=arm, trial=trial, readers=count)), flush=True)

    qualified = True
    for count, rows in results.items():
        print(json.dumps(dict(summary_readers=count)), flush=True)
        report = {arm: (median, spread) for arm, median, spread in fixture.summaries(rows)}
        named_median, _ = report['named']
        zvol_median, _ = report['zvol']
        stable = all(max(spread.values()) <= 5 for _, spread in report.values())
        iops_ratio = named_median['iops'] / zvol_median['iops']
        p95_ratio = named_median['p95_ms'] / zvol_median['p95_ms']
        passed = stable and iops_ratio >= 1 and p95_ratio <= 1
        print(json.dumps(dict(readers=count, stable=stable, matched_warm_target=passed,
                              named_over_zvol_iops=iops_ratio, named_over_zvol_p95=p95_ratio)), flush=True)
        qualified &= passed
    return qualified


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--samples', type=int, default=8192, help='verified probes per reader per trial')
    parser.add_argument('--zvol-id', type=Path, help='identify exact zvols when udev is not running')
    args = parser.parse_args()
    if not 1 <= args.samples <= fixture.SAMPLES:
        parser.error(f'--samples must be between 1 and {fixture.SAMPLES}')
    cli = args.cli.resolve(strict=True)
    work = args.scratch.resolve()
    assert os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and not block.ublk_present()
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    stat = os.statvfs(work.parent)
    assert stat.f_bavail * stat.f_frsize >= 2 * fixture.MEMBER
    assert command('sha256sum', cli).split()[0] == args.sha256 and 'LD_PRELOAD' not in os.environ
    zvol_id = args.zvol_id.resolve(strict=True) if args.zvol_id else None
    work.mkdir(mode=0o700)
    print(args.sha256, command('uname', '-r'), command('zfs', 'version'), sep='\n', flush=True)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    qualified = run(cli, work, args.samples, zvol_id)
    assert not block.ublk_present()
    for image in work.glob('*.img'):
        assert not command('losetup', '-j', image)
    return 0 if qualified else 1


if __name__ == '__main__':
    raise SystemExit(main())
