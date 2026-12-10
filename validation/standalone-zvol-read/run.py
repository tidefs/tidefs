# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Sustained warm exact reads through a standalone named volume and a zvol."""
import argparse
import contextlib
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import random
import statistics

# Reuse the same direct I/O, safe attachment cleanup, and latency boundaries
# as the canonical pack comparison. Only the setup and workload differ.
spec = importlib.util.spec_from_file_location(
    'block_fixture', Path(__file__).resolve().parents[1] / 'auxiliary-pack-zvol' / 'run.py')
block = importlib.util.module_from_spec(spec)
spec.loader.exec_module(block)

PAYLOAD = 512 << 10
VOLUME = 64 << 20
MEMBER = 256 << 20
REQUEST = 4096
SAMPLES = 65536
ORDERS = (('zvol', 'named'), ('named', 'zvol'), ('zvol', 'named'))


def command(*args):
    return block.command(*args)


@contextlib.contextmanager
def loop_device(path):
    with path.open('xb') as f:
        f.truncate(MEMBER)
    device = command('losetup', '--find', '--show', path)
    try:
        command('udevadm', 'settle', '--timeout=10')
        yield device
    finally:
        command('losetup', '--detach', device)


def zvol_wait(name):
    path = Path('/dev/zvol', name, 'read')
    return block.wait_for(lambda: path if path.is_block_device() else None,
                          lambda: f'no zvol device at {path}')


@contextlib.contextmanager
def reopened_zvol(name, scan):
    command('zpool', 'import', '-N', '-o', 'cachefile=none', '-d', scan, name)
    try:
        yield zvol_wait(name)
    finally:
        command('zpool', 'export', name)


def loop_reads(device):
    stats = Path('/sys/class/block', Path(device).name, 'stat').read_text().split()
    return int(stats[0]), 512 * int(stats[2])


def summaries(rows):
    for arm, runs in rows.items():
        medians = {k: statistics.median(r[k] for r in runs)
                   for k in ('iops', 'p95_ms', 'steal_pct')}
        spread = {k: max(abs(r[k] / medians[k] - 1) for r in runs) * 100
                  for k in ('iops', 'p95_ms')}
        print(json.dumps(dict(arm=arm, median=medians, max_deviation_pct=spread)), flush=True)
        yield arm, medians, spread


def run(cli, work):
    name = hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    pool = f'tfsnamed{name}'
    zpool = f'tfsref{name}'
    target = f'{pool}/read'
    data = random.Random(20261210).randbytes(PAYLOAD)
    rng = random.Random(301)
    offsets = [rng.randrange(0, PAYLOAD, REQUEST) for _ in range(SAMPLES)]
    print(json.dumps(dict(working_bytes=PAYLOAD, volume_bytes=VOLUME, loop_bytes=MEMBER,
                          samples=SAMPLES, request=REQUEST, order=ORDERS,
                          payload_sha256=hashlib.sha256(data).hexdigest())), flush=True)
    with loop_device(work / 'named.img') as named, loop_device(work / 'zvol.img') as ref:
        command(cli, 'pool', 'create', pool, '--no-mount', '--devices', named)
        command(cli, 'volume', 'create', target, '--size', str(VOLUME), '--devices', named)
        attach = [cli, 'block', 'attach', target, '--devices', named, '--queue-depth', '8']
        with block.attach(attach, work / 'named-seed.log') as disk:
            block.seed(disk, data)

        scan = work / 'zvol-import'
        scan.mkdir()
        (scan / 'vdev').symlink_to(ref)
        command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
                '-O', 'mountpoint=none', zpool, ref)
        try:
            vol = f'{zpool}/read'
            command('zfs', 'create', '-V', str(VOLUME), '-b', str(REQUEST),
                    '-o', 'checksum=on', '-o', 'compression=off', '-o', 'primarycache=all',
                    '-o', 'sync=standard', vol)
            block.seed(zvol_wait(zpool), data)
            command('zpool', 'sync', zpool)
            print(command('zfs', 'get', '-H', 'volsize,volblocksize,checksum,compression,primarycache,sync', vol),
                  flush=True)
        finally:
            command('zpool', 'export', zpool)

        results = {'zvol': [], 'named': []}
        for trial, order in enumerate(ORDERS, 1):
            for arm in order:
                device = ref if arm == 'zvol' else named
                carrier = (reopened_zvol(zpool, scan) if arm == 'zvol' else
                           block.attach(attach, work / f'named-{trial}.log'))
                with carrier as disk:
                    before = loop_reads(device)
                    result = block.measure(disk, data, REQUEST, offsets)
                    after = loop_reads(device)
                result['loop_reads_including_warmup'] = after[0] - before[0]
                result['loop_read_bytes_including_warmup'] = after[1] - before[1]
                results[arm].append(result)
                print(json.dumps(dict(result, arm=arm, trial=trial)), flush=True)

    report = {arm: (median, spread) for arm, median, spread in summaries(results)}
    z, z_spread = report['zvol']
    t, t_spread = report['named']
    iops_ratio = t['iops'] / z['iops']
    p95_ratio = t['p95_ms'] / z['p95_ms']
    stable = max(*z_spread.values(), *t_spread.values()) <= 5
    qualified = (stable and iops_ratio >= 1 - z_spread['iops'] / 100
                 and p95_ratio <= 1 + z_spread['p95_ms'] / 100)
    print(json.dumps(dict(stable=stable, matched_warm_target=qualified,
                          named_over_zvol_iops=iops_ratio, named_over_zvol_p95=p95_ratio)), flush=True)
    return qualified


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path)
    opts = parser.parse_args()
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and not block.ublk_present()
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    stat = os.statvfs(work.parent)
    assert stat.f_bavail * stat.f_frsize >= 2 * MEMBER
    assert command('sha256sum', cli).split()[0] == opts.sha256
    work.mkdir(mode=0o700)
    print(opts.sha256, command('uname', '-r'), command('zfs', 'version'), sep='\n', flush=True)
    assert 'LD_PRELOAD' not in os.environ
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    qualified = run(cli, work)
    assert not block.ublk_present()
    for image in work.glob('*.img'):
        assert not command('losetup', '-j', image)
    return 0 if qualified else 1


if __name__ == '__main__':
    raise SystemExit(main())
