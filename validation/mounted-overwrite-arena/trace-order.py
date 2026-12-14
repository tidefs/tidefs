#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Distinguish a range-limited sync from the arena's whole-file prepare."""

import argparse
import ctypes
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile


PAGE = 4096
SECTOR = 512
SELECTOR = 256 << 10
BODY = 4 << 20
SIZE = 8 << 20
EXTENT = re.compile(r'^\s*\d+:\s*(\d+)\.\.\s*(\d+):\s*(\d+)\.\.', re.M)
ISSUE = re.compile(r'block_rq_issue: (\d+,\d+) (\S+) \d+ \([^)]*\) (\d+) \+ (\d+) ')
WAIT_BEFORE_WRITE_WAIT_AFTER = 1 | 2 | 4


def range_wait(fd, at):
    sync = ctypes.CDLL(None, use_errno=True).sync_file_range
    sync.argtypes = [ctypes.c_int, ctypes.c_longlong, ctypes.c_longlong, ctypes.c_uint]
    if sync(fd, at, PAGE, WAIT_BEFORE_WRITE_WAIT_AFTER):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def sector_map(path):
    device = os.stat(path).st_dev
    # filefrag's physical sectors are relative to the filesystem device.
    # The fixture admits a whole disk so no partition-origin bias applies.
    info = subprocess.check_output(['filefrag', f'-b{SECTOR}', '-v', str(path)], text=True)
    extents = [tuple(map(int, row)) for row in EXTENT.findall(info)]

    def locate(at):
        block = at // SECTOR
        matches = [physical + block - start for start, end, physical in extents
                   if start <= block and block + PAGE // SECTOR - 1 <= end]
        if len(matches) != 1:
            raise RuntimeError(f'unmapped test page at {at}: {info}')
        return matches[0]

    return f'{os.major(device)},{os.minor(device)}', locate(BODY), locate(SELECTOR)


def checked_write(fd, value, at, flags=0):
    if os.pwritev(fd, [value], at, flags) != len(value):
        raise RuntimeError('short test write')


def sample(instance, member, device, body_sector, selector_sector, trial, mode):
    value = bytes([trial + 2]) * PAGE

    def setting(name, value):
        (instance / name).write_text(value)

    fd = os.open(member, os.O_RDWR | os.O_CLOEXEC)
    try:
        setting('trace', '')
        setting('tracing_on', '1')
        setting('trace_marker', 'tidefs-start')
        checked_write(fd, value, BODY)
        if mode == 'whole-file':
            os.fdatasync(fd)
        if mode == 'range-wait':
            range_wait(fd, BODY)
        setting('trace_marker', 'tidefs-before-selector')
        if mode == 'whole-file':
            checked_write(fd, value, SELECTOR)
            os.fdatasync(fd)
        else:
            checked_write(fd, value, SELECTOR, os.RWF_DSYNC)
        setting('trace_marker', 'tidefs-selector-return')
        # Force the remaining dirty bytes out in a separately marked window.
        os.fdatasync(fd)
        setting('trace_marker', 'tidefs-end')
        setting('tracing_on', '0')
        trace = (instance / 'trace').read_text()
        if os.pread(fd, PAGE, BODY) != value or os.pread(fd, PAGE, SELECTOR) != value:
            raise RuntimeError('exact file bytes did not match after cleanup sync')
    finally:
        setting('tracing_on', '0')
        os.close(fd)

    entries = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', trace)
    if entries is None or entries[1] != entries[2]:
        raise RuntimeError(f'missing or overwritten trace events: {trace}')
    markers = ('tidefs-start', 'tidefs-before-selector', 'tidefs-selector-return', 'tidefs-end')
    if not all(trace.count(marker) == 1 for marker in markers):
        raise RuntimeError(f'lost or duplicate trace marker: {trace}')
    cuts = [trace.index(marker) for marker in markers]
    if cuts != sorted(cuts):
        raise RuntimeError(f'out-of-order trace markers: {trace}')

    def issued(window):
        result = []
        for dev, op, start, count in ISSUE.findall(window):
            if dev != device:
                continue
            start, count = int(start), int(count)
            if 'W' in op:
                for name, first in [('body', body_sector), ('selector', selector_sector)]:
                    if start < first + PAGE // SECTOR and first < start + count:
                        result.append(name)
            if op.startswith('F') and count == 0:
                result.append('flush')
        return result

    phases = [issued(trace[a:b]) for a, b in zip(cuts, cuts[1:])]
    print(mode, trial, *phases, flush=True)
    if 'selector' not in phases[1]:
        raise RuntimeError(f'selector write not observed: {trace}')
    if mode == 'whole-file' and phases[0][:2] != ['body', 'flush']:
        raise RuntimeError(f'whole-file prepare did not exhibit body then flush: {trace}')
    if mode == 'range-wait' and phases[0] != ['body']:
        raise RuntimeError(f'range wait did not exhibit only body write: {trace}')
    return (mode == 'selector-dsync' and not any('body' in phase for phase in phases[:2])
            and 'body' in phases[2])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--disposable-host', required=True)
    parser.add_argument('--scratch', required=True, type=Path)
    parser.add_argument('--disk', required=True, type=Path)
    args = parser.parse_args()
    if os.getuid() != 0 or socket.gethostname() != args.disposable_host:
        parser.error('run as root on the named disposable local host')
    if not args.scratch.is_mount() or args.scratch.is_symlink():
        parser.error('scratch must be a dedicated mounted directory')
    mounted = subprocess.check_output(['findmnt', '-nr', '-M', str(args.scratch), '-o', 'SOURCE,FSTYPE'], text=True).split()
    disk_info = subprocess.check_output(['lsblk', '-dnro', 'TYPE,SERIAL,UUID', str(args.disk)], text=True).split()
    if (len(mounted) != 2 or mounted[1] != 'ext4'
            or args.disk.resolve(strict=True) != Path(mounted[0]).resolve(strict=True)
            or disk_info != ['disk', 'TIDEFSEVAL', '5826335d-74cf-4921-9086-a71cf9b037cc']):
        parser.error('scratch must be ext4 on the reserved whole TIDEFSEVAL disk')

    instance = Path('/sys/kernel/tracing/instances') / f'tidefs-order-{os.getpid()}'
    instance.mkdir()
    try:
        (instance / 'tracing_on').write_text('0')
        (instance / 'trace_clock').write_text('global')
        (instance / 'events/block/block_rq_issue/enable').write_text('1')
        with tempfile.TemporaryDirectory(prefix='tidefs-order-', dir=args.scratch) as root:
            path = Path(root) / 'member'
            with path.open('xb') as file:
                file.write(b'\x01' * SIZE)
                file.flush()
                os.fdatasync(file.fileno())
            device, body, selector = sector_map(path)
            print(f'device={device} body_sector={body} selector_sector={selector}', flush=True)
            absent_before_return = 0
            for trial in range(9):
                mode = ('whole-file', 'selector-dsync', 'range-wait')[trial % 3]
                absent_before_return += sample(instance, path, device, body, selector, trial, mode)
            if not absent_before_return:
                raise RuntimeError('inconclusive: no selector sync returned before body issue')
            print(f'counterexamples={absent_before_return} of 3 selector-dsync trials')
    finally:
        instance.rmdir()


if __name__ == '__main__':
    main()
