#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Capture a bounded generic/076 companion, then check it after reopen."""

import argparse
import os
from pathlib import Path
import re
import stat
import subprocess as sp
import time


MIB = 1024 * 1024
FILE_SIZE = 64 * 1024
FILE_NAME = 'generic-076-witness'


def require_scratch(mount, dev):
    found = sp.check_output(['findmnt', '-nro', 'FSTYPE,SOURCE', '-M', mount], text=True).split()
    if len(found) != 2 or found[0] not in ('fuse', 'ext4'):
        raise ValueError(f'not a supported scratch mount: {found}')
    if not stat.S_ISBLK(dev.stat().st_mode):
        raise ValueError(f'not a local block device: {dev}')
    if found[0] == 'ext4' and Path(found[1]).stat().st_rdev != dev.stat().st_rdev:
        raise ValueError('ext4 mount does not use the requested device')
    return dev.stat().st_rdev


def publish(file, out, generation):
    payload = bytes((generation * 29 + offset) % 256 for offset in range(256)) * (FILE_SIZE // 256)
    if os.pwrite(file, payload, 0) != FILE_SIZE:
        raise IOError('short write to sentinel')
    os.fsync(file)
    out.write(f'publish {generation}\n')


def history(path):
    return {(int(worker), int(op)) for worker, op in re.findall(
        r'^([01])/(\d+):', path.read_text(errors='replace'), re.M)}


def stress_started(child, path):
    end = time.monotonic() + 15
    while child.poll() is None and time.monotonic() < end:
        observed = history(path)
        if {0, 1} <= {worker for worker, _ in observed}:
            return
        time.sleep(0.01)
    raise RuntimeError('did not observe both stress workers starting')


def capture(mount, dev, tool, evidence):
    device_id = require_scratch(mount, dev)
    evidence.mkdir()
    target = mount / FILE_NAME
    log = evidence / 'fsstress.stdout'
    trace = evidence / 'fsstress.trace'
    errors = evidence / 'fsstress.stderr'
    # The tracing status catches worker failure even if the pinned parent
    # ignores the result of wait(). Kill tracees if the tracer is cancelled.
    cmd = ['strace', '--kill-on-exit', '-f', '-ttt', '-e', 'trace=exit_group', '-o', trace,
           tool, '-d', mount / 'stress-076', '-p', '2', '-n', '2000', '-s', '1729', '-v']
    capacity = int(sp.check_output(['blockdev', '--getsize64', dev], text=True))
    if capacity < 4 * MIB or capacity > 512 * MIB:
        raise ValueError('companion requires an owned 4–512 MiB device')
    (mount / 'stress-076').mkdir()
    with log.open('wb') as stdout, errors.open('wb') as stderr:
        child = sp.Popen(cmd, stdout=stdout, stderr=stderr)
        try:
            stress_started(child, log)
            with dev.open('rb', buffering=0) as raw, target.open('xb+', buffering=0) as file, \
                    (evidence / 'scan').open('x') as out:
                if os.fstat(raw.fileno()).st_rdev != device_id:
                    raise RuntimeError('raw device identity changed before scan')
                first = raw.read(MIB)
                if not first:
                    raise IOError('raw scan returned early EOF')
                out.write(f'read {len(first)}\n')
                publish(file.fileno(), out, 1)
                first_sync = time.time_ns()
                left = capacity - len(first)
                while chunk := raw.read(MIB):
                    left -= len(chunk)
                    out.write(f'read {len(chunk)}\n')
                    if left < 0:
                        raise IOError('raw scan exceeded device capacity')
                if left:
                    raise IOError(f'raw scan reached EOF with {left} bytes remaining')
                out.write('eof\n')
                child.wait(timeout=160)
                if child.returncode:
                    raise sp.CalledProcessError(child.returncode, cmd)
                publish(file.fileno(), out, 2)
                inode = os.fstat(file.fileno()).st_ino
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=15)
    lines = trace.read_text()
    exits = re.findall(r'^\s*(\d+)\s+(\d+)\.(\d{6}) +\+\+\+ exited with 0 \+\+\+$', lines, re.M)
    # Some pinned operations are silent even with -v. Require both final
    # indices (known to log in this seeded run), not 4,000 log records.
    if (len({pid for pid, _, _ in exits}) != 3 or errors.stat().st_size
            or not {(0, 1999), (1, 1999)} <= history(log)):
        raise RuntimeError(f'incomplete stress run, see {log}, {errors}, and {trace}')
    if any(int(sec) * 10**9 + int(usec) * 1000 <= first_sync for _, sec, usec in exits):
        raise RuntimeError('a stress process exited before the first publish receipt')
    fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)
    (evidence / 'geometry').write_text(f'{capacity} {device_id} {inode}\n')
    print(f'076: read {capacity} device bytes through EOF; both 2,000-operation workers completed', flush=True)


def verify(mount, dev, oracle, evidence):
    device_id = require_scratch(mount, dev)
    capacity, stored_device_id, inode = (evidence / 'geometry').read_text().split()
    current_capacity = sp.check_output(['blockdev', '--getsize64', dev], text=True).strip()
    if device_id != int(stored_device_id) or current_capacity != capacity:
        raise RuntimeError('raw device identity or size changed on reopen')
    target = mount / FILE_NAME
    if target.stat().st_ino != int(inode):
        raise RuntimeError('inode changed on reopen')
    trace = evidence / 'verified-scan'
    with trace.open('x') as out:
        out.write((evidence / 'scan').read_text())
        out.write('reopen\n')
    sp.run([oracle, capacity, str(FILE_SIZE), trace, target], check=True, timeout=30)
    print('076: reopened inode, EOF and every generation-2 sentinel byte matched', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stage', choices=('capture', 'verify'))
    parser.add_argument('scratch_mount', type=Path)
    parser.add_argument('owned_block_device', type=Path)
    parser.add_argument('helper', type=Path, help='pinned fsstress for capture, extracted checker for verify')
    parser.add_argument('evidence', type=Path)
    args = parser.parse_args()
    (capture if args.stage == 'capture' else verify)(
        args.scratch_mount, args.owned_block_device, args.helper, args.evidence)


if __name__ == '__main__':
    main()
