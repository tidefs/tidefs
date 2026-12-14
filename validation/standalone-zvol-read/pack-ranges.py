# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare sealed named-pack read ranges, with OpenZFS as the warm reference."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import random
import importlib.util

spec = importlib.util.spec_from_file_location("shared", Path(__file__).with_name("shared.py"))
shared = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shared)

fixture = shared.fixture
block = shared.block
command = fixture.command
SIZES = (4096, 65536)
ARMS = ('pages', 'gather', 'zvol')
WORKING_BYTES = 256 << 10


def named_pack(cli, root, member, arm, data, tag):
    pool = f'tfs{arm}{tag}'
    target = f'{pool}/read'
    packs = root / f'{arm}-packs'
    packs.mkdir(mode=0o700)
    command(cli, 'pool', 'create', pool, '--no-mount', '--devices', member)
    command(cli, 'volume', 'create', target, '--size', str(fixture.VOLUME), '--devices', member)
    attach = [cli, 'block', 'attach', target, '--devices', member, '--queue-depth', '8']
    with block.attach(attach, root / f'{arm}-seed.log') as disk:
        block.seed(disk, data)
        seq = (Path('/sys/class/block') / disk.name / 'diskseq').read_text()
        base = [cli, 'block', 'local-packs', target, '--json']
        status = json.loads(command(*base, 'status'))
        assert status['directory'] is None, status
        identity = ['--instance', status['instance']]
        result = json.loads(command(*base, 'configure', packs, *identity))
        assert Path(result['directory']) == packs, result
        options = ['--page-ranges']
        assert json.loads(command(*base, 'move', '0', *identity, *options))['moved'] is True
        assert json.loads(command(*base, 'move', '0', *identity, *options))['moved'] is False
        assert (Path('/sys/class/block') / disk.name / 'diskseq').read_text() == seq
    pack, = (packs / '.selected').iterdir()
    assert pack.read_bytes() == data
    return attach


def run(cli, control, root, samples, zvol_id):
    data = random.Random(20261213).randbytes(WORKING_BYTES)
    tag = hashlib.sha256(os.fsencode(root)).hexdigest()[:12]
    rng = random.Random(301)
    offsets = {size: [rng.randrange(0, len(data), size) for _ in range(samples)] for size in SIZES}
    print(json.dumps(dict(samples=samples, working_bytes=len(data), requests=SIZES,
                          working_sha256=hashlib.sha256(data).hexdigest())), flush=True)
    with ExitStack() as stack:
        devices = {arm: stack.enter_context(fixture.loop_device(root / f'{arm}.img', settle=False)) for arm in ARMS}
        attaches = {arm: named_pack(binary, root, devices[arm], arm, data, tag)
                    for arm, binary in (('pages', control), ('gather', cli))}
        ref = f'tfsranges{tag}'
        scan = root / 'zvol-import'
        scan.mkdir()
        (scan / 'vdev').symlink_to(devices['zvol'])
        command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
                '-O', 'mountpoint=none', ref, devices['zvol'])
        try:
            command('zfs', 'create', '-s', '-V', str(fixture.VOLUME), '-b', '4096',
                    '-o', 'checksum=on', '-o', 'compression=off', '-o', 'primarycache=all',
                    '-o', 'dedup=off', '-o', 'sync=standard', f'{ref}/read')
            block.seed(shared.zvol_device(ref, 'read', zvol_id), data)
            command('zpool', 'sync', ref)
        finally:
            command('zpool', 'export', ref)
        rows = {size: {arm: [] for arm in ARMS} for size in SIZES}
        orders = (ARMS, ARMS[1:] + ARMS[:1], ARMS[2:] + ARMS[:2])
        for trial, order in enumerate(orders + tuple(row[::-1] for row in orders), 1):
            for arm in order:
                ctx = (shared.zvol_devices(ref, scan, 1, zvol_id) if arm == 'zvol' else
                       block.attach(attaches[arm], root / f'{arm}-{trial}.log'))
                with ctx as opened:
                    disk = opened[0] if arm == 'zvol' else opened
                    for size in (SIZES if trial % 2 else SIZES[::-1]):
                        row = block.measure(disk, data, size, offsets[size])
                        rows[size][arm].append(row)
                        print(json.dumps(dict(arm=arm, trial=trial, size=size, **row)), flush=True)
    for size, by_arm in rows.items():
        print(json.dumps(dict(summary_size=size)), flush=True)
        results = {arm: (median, spread) for arm, median, spread in fixture.summaries(by_arm)}
        for arm in ARMS[:2]:
            median, spread = results[arm]
            zvol, noise = results['zvol']
            print(json.dumps(dict(size=size, arm=arm, stable=max(*spread.values(), *noise.values()) <= 5,
                                  iops_ratio=median['iops'] / zvol['iops'],
                                  p95_ratio=median['p95_ms'] / zvol['p95_ms'])), flush=True)
        pages, pages_noise = results['pages']
        gather, gather_noise = results['gather']
        print(json.dumps(dict(size=size, comparison='gather/pages',
                              stable=max(*pages_noise.values(), *gather_noise.values()) <= 5,
                              iops_ratio=gather['iops'] / pages['iops'],
                              p95_ratio=gather['p95_ms'] / pages['p95_ms'])), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--control', type=Path, required=True)
    parser.add_argument('--control-sha256', required=True)
    parser.add_argument('--zvol-id', type=Path, required=True)
    parser.add_argument('--samples', type=int, default=4096)
    args = parser.parse_args()
    if not 1024 <= args.samples <= fixture.SAMPLES:
        parser.error(f'--samples must be between 1024 and {fixture.SAMPLES}')
    cli = args.cli.resolve(strict=True)
    control = args.control.resolve(strict=True)
    root = args.scratch.resolve()
    assert os.geteuid() == 0 and os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and not block.ublk_present()
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', root.parent) == 'ext4'
    stat = os.statvfs(root.parent)
    assert stat.f_bavail * stat.f_frsize >= 3 * fixture.MEMBER
    assert command('sha256sum', cli).split()[0] == args.sha256 and 'LD_PRELOAD' not in os.environ
    assert command('sha256sum', control).split()[0] == args.control_sha256
    root.mkdir(mode=0o700)
    print(args.sha256, args.control_sha256, command('uname', '-r'), command('zfs', 'version'), sep='\n', flush=True)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '53' * 32
    run(cli, control, root, args.samples, args.zvol_id.resolve(strict=True))
    assert not block.ublk_present()
    for image in root.glob('*.img'):
        assert not command('losetup', '-j', image)
    print('PACK-RANGE-TIMING-DONE', flush=True)


if __name__ == '__main__':
    main()
