# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Disposable-disk admission and mkfs for the serial K7 guest, never the host."""
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import uuid


TARGETS = ('/mnt/tidefs', '/mnt/tidefs-scratch')
BLOCK = Path('/sys/block')


def selected(serials):
    if len(set(serials)) != 2 or not all(serials):
        raise ValueError('test and scratch need distinct serials')
    matches = {s: [] for s in serials}
    for disk in BLOCK.iterdir():
        if re.fullmatch(r'vd[a-z]+', disk.name):
            serial = (disk/'serial').read_text().rstrip('\n')
            if serial in matches:
                matches[serial].append('/dev/' + disk.name)
    if any(len(paths) != 1 for paths in matches.values()):
        raise ValueError('missing or ambiguous disposable virtio disk')
    return [matches[s][0] for s in serials]


def request(args):
    if args[:1] == ['--']:
        args = args[1:]
    if len(args) == 1:
        return args[0], None
    if len(args) == 2 and args[0].startswith('--size-bytes='):
        value = args[0].split('=', 1)[1]
    elif len(args) == 3 and args[0] == '--size-bytes':
        value = args[1]
    else:
        raise ValueError('expected [--size-bytes=N] DEVICE')
    if not re.fullmatch(r'[1-9][0-9]{0,18}', value):
        raise ValueError('requested size must be a positive decimal byte count')
    return args[-1], int(value)


def run(*args):
    subprocess.run(args, check=True)


def preflight(dev, target, capacity, requested):
    disk = BLOCK/Path(dev).name
    sector = int((disk/'queue/logical_block_size').read_text())
    size = int((disk/'size').read_text()) * 512
    limit = size if requested is None else requested
    if (size != capacity or sector < 512 or sector & (sector-1) or
            not 0 < limit <= size or limit % sector):
        raise ValueError('invalid disk geometry or requested format size')
    if (int((disk/'ro').read_text()) != 0 or any((disk/'holders').iterdir()) or
            any(re.fullmatch(disk.name + r'[0-9]+', p.name) for p in disk.iterdir())):
        raise ValueError('read-only, held or partitioned disk')
    # Reuse the mount guard: includes mounts elsewhere and an occupied target.
    run(sys.executable, Path(__file__).with_name('k7_pool_mount.py'), 'vacant', target, dev)
    # Also refuse kernel claims not visible in this mount namespace, e.g. swap.
    fd = os.open(dev, os.O_RDONLY | os.O_EXCL | os.O_NOFOLLOW)
    try:
        st = os.fstat(fd)
        number = f'{os.major(st.st_rdev)}:{os.minor(st.st_rdev)}'
        if not stat.S_ISBLK(st.st_mode) or (disk/'dev').read_text().strip() != number:
            raise ValueError('device node does not identify the selected disk')
    finally:
        os.close(fd)
    return limit


def format_disk(dev, size, limit):
    # The caller runs one row at a time; the guest does not hotplug these disks.
    name = None
    target = dev
    if limit < size:
        candidate = 'tidefs-xfstests-' + uuid.uuid4().hex
        # dm-linear always uses 512-byte sectors, including on 4Kn disks.
        run('dmsetup', 'create', candidate, '--table', f'0 {limit // 512} linear {dev} 0')
        name = candidate  # cleanup only a mapping successfully created by this call
        target = '/dev/mapper/' + name
    try:
        if int(subprocess.check_output(['blockdev', '--getsize64', target])) != limit:
            raise ValueError('format target size changed')
        run('wipefs', '-a', target)
        # Reformat the entire admitted extent, including redundant labels near its end.
        run('dd', 'if=/dev/zero', 'of=' + target, 'bs=1M', 'iflag=count_bytes',
            f'count={limit}', 'conv=fsync,notrunc', 'status=none')
        run('tidefsctl', 'pool', 'create', '--no-mount', 'k7_vfs_xfstests_' + uuid.uuid4().hex,
            '--devices', target, '--json')
        if name:
            run('blockdev', '--flushbufs', target)
    finally:
        if name:
            run('dmsetup', 'remove', '--retry', name)


def main(capacity_mib, test_serial, scratch_serial, action, *args):
    capacity = int(capacity_mib) << 20
    devices = selected((test_serial, scratch_serial))
    if action == 'select' and not args:
        print(*devices, sep='\n')
        return
    if action == 'ready' and len(args) == 2 and args[0] in ('test', 'scratch'):
        idx = ('test', 'scratch').index(args[0])
        if args[1] != devices[idx]:
            raise ValueError('selected disk changed roles')
        preflight(devices[idx], TARGETS[idx], capacity, None)
    elif action == 'format':
        dev, requested = request(list(args))
        if dev not in devices:
            raise ValueError('not a selected disposable disk')
        limit = preflight(dev, TARGETS[devices.index(dev)], capacity, requested)
        format_disk(dev, capacity, limit)
    else:
        raise ValueError('invalid guest disk command')


if __name__ == '__main__':
    try:
        main(*sys.argv[1:])
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit(f'K7 disposable disk: {exc}')
