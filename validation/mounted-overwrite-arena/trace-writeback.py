#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute early block requests to a mounted compact WRITE's staged pair."""

import argparse
import json
import os
from pathlib import Path
import re
import runpy
import socket
import subprocess as sp
import tempfile


HERE = Path(__file__).resolve().parent
write = runpy.run_path(str(HERE / 'compact-write.py'))
order = runpy.run_path(str(HERE / 'trace-order.py'))
GRAIN, DATA = write['GRAIN'], write['DATA']
SECTOR = order['SECTOR']
BODY = DATA + 3 * GRAIN


def sectors(path):
    info = sp.check_output(['filefrag', f'-b{SECTOR}', '-v', path], text=True, timeout=5)
    extents = [tuple(map(int, row)) for row in order['EXTENT'].findall(info)]
    mapped = set()
    for block in range(BODY // SECTOR, (BODY + 2 * GRAIN) // SECTOR):
        physical, = [start + block - lo for lo, hi, start in extents if lo <= block <= hi]
        mapped.add(physical)
    assert len(mapped) == 2 * GRAIN // SECTOR
    return mapped


def window(trace, device, wanted):
    entries = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', trace)
    assert entries and entries[1] == entries[2], 'trace lost events'
    markers = ('tidefs-start', 'tidefs-before-witness', 'tidefs-return')
    assert all(trace.count(marker) == 1 for marker in markers)
    start, witness, end = [trace.index(marker) for marker in markers]
    assert start < witness < end
    rows = []
    for part in (trace[start:witness], trace[witness:end]):
        coverage, flushes = set(), 0
        for dev, op, first, count in order['ISSUE'].findall(part):
            if dev != device:
                continue
            first, count = int(first), int(count)
            if 'W' in op:
                coverage.update(wanted.intersection(range(first, first + count)))
            if op.startswith('F') and count == 0:
                flushes += 1
        rows.append((coverage, flushes))
    assert rows[0][0] | rows[1][0] == wanted, 'missing body sectors'
    return dict(early_body_sectors=len(rows[0][0]), later_body_sectors=len(rows[1][0]),
                early_flushes=rows[0][1], later_flushes=rows[1][1])


def sample(case, instance, device, enabled):
    def put(name, value):
        (instance / name).write_text(value)

    case.lane('read')
    case.lane('write')
    owner = case.mount(0, cut='before-witness')
    old = case.choices(0)
    # Initialize the exact unselected destinations so filefrag can identify
    # their sectors without forcing any writeback during the measured window.
    with case.members[0].open('r+b', buffering=0) as member:
        assert os.pwrite(member.fileno(), bytes(2 * GRAIN), BODY) == 2 * GRAIN
        os.fdatasync(member.fileno())
    wanted = sectors(case.members[0])
    (case.path / 'arm').touch()
    put('trace', '')
    put('tracing_on', '1')
    try:
        put('trace_marker', 'tidefs-start')
        writer = case.alpha(0, ord('X'))
        write['until'](lambda: (case.path / 'cut-ready').exists(), 'publisher did not park')
        put('trace_marker', 'tidefs-before-witness')
        assert writer.poll() is None
        assert case.choices(0) == old
        (case.path / 'cut-release').touch()
        write['exact'](writer, b'')
        put('trace_marker', 'tidefs-return')
    finally:
        put('tracing_on', '0')
    assert sectors(case.members[0]) == wanted, 'fixture moved its physical extents'
    if enabled:
        assert (case.path / 'hints').read_text().splitlines() == [f'{BODY} {2 * GRAIN} 2']
    case.stop(0, owner)
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord('X'))
    for grain, byte in enumerate(b'ABC'):
        case.grain(0, grain, byte)
    case.stop(0, owner)
    return window((instance / 'trace').read_text(), device, wanted)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--disposable-host', required=True)
    parser.add_argument('--scratch', required=True, type=Path)
    parser.add_argument('--disk', required=True, type=Path)
    parser.add_argument('--scratch-uuid', required=True)
    parser.add_argument('--bin-dir', required=True, type=Path)
    args = parser.parse_args()
    if (os.getuid() != 0 or socket.gethostname() != args.disposable_host
            or os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt')):
        parser.error('requires root on the named disposable host in a private mount namespace')
    mounted = sp.check_output(['findmnt', '-nr', '-M', args.scratch, '-o', 'SOURCE,FSTYPE'], text=True).split()
    disk_info = sp.check_output(['lsblk', '-dnro', 'TYPE,SERIAL,UUID', args.disk], text=True).split()
    if (not args.scratch.is_mount() or args.scratch.is_symlink() or len(mounted) != 2 or mounted[1] != 'ext4'
            or args.disk.resolve(strict=True) != Path(mounted[0]).resolve(strict=True)
            or disk_info != ['disk', 'TIDEFSEVAL', args.scratch_uuid]):
        parser.error('scratch must be the dedicated ext4 TIDEFSEVAL whole disk and exact UUID')
    dev = args.scratch.stat().st_dev
    device = f'{os.major(dev)},{os.minor(dev)}'
    instance = Path('/sys/kernel/tracing/instances') / f'tidefs-writeback-{os.getpid()}'
    with tempfile.TemporaryDirectory(prefix='tidefs-trace-writeback-', dir=args.scratch) as root:
        root = Path(root)
        shim, wire = root / 'cut.so', root / 'wire.so'
        for lib, src in ((shim, 'cut.c'), (wire, 'write-flags.c')):
            sp.run(['cc', '-std=gnu11', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                    '-o', lib, HERE / src, '-ldl'], check=True, timeout=15)
        instance.mkdir()
        try:
            (instance / 'tracing_on').write_text('0')
            (instance / 'trace_clock').write_text('global')
            (instance / 'events/block/block_rq_issue/enable').write_text('1')
            for i, enabled in enumerate((False, True, True, False, False, True)):
                child = root / str(i)
                child.mkdir()
                case = write['Case'](child, args.bin_dir.resolve(), shim, wire, pair=True, writeback=enabled)
                try:
                    print(json.dumps(dict(trial=i + 1, writeback=enabled, **sample(case, instance, device, enabled))), flush=True)
                finally:
                    case.close()
        finally:
            instance.rmdir()


if __name__ == '__main__':
    main()
