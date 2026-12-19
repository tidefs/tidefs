#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare sparse seeks on a second descriptor before and after writer fsync."""
import argparse
from contextlib import ExitStack
import errno
import mmap
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, require_private_runtime

CHUNK = 128 << 10
SIZE = 5 * CHUNK
START = CHUNK
FAR_HOLE = 3 * CHUNK
PAYLOAD = b'12345678'


def seek(fd, start, whence):
    previous = os.lseek(fd, 7, os.SEEK_SET)
    try:
        result = os.lseek(fd, start, whence)
    except OSError as error:
        assert error.errno == errno.ENXIO, (start, whence, error)
        assert os.lseek(fd, 0, os.SEEK_CUR) == previous
        return None
    assert os.lseek(fd, 0, os.SEEK_CUR) == result
    return result


def observe(label, rd, start, payload, expected_data, *, allow_pending=False):
    assert os.fstat(rd).st_size == SIZE
    assert os.pread(rd, len(payload), start) == payload, label
    data = seek(rd, start, os.SEEK_DATA)
    hole = seek(rd, start, os.SEEK_HOLE)
    print(f'{label}: data={data} hole={hole}', flush=True)
    if expected_data:
        # ext4 and TideFS report different allocation granularity. On the
        # writeback control a WRITE may arrive between the two seek calls.
        assert data == start or (allow_pending and data is None), (label, data)
        has_hole_after_data = start + len(payload) <= hole <= start + CHUNK
        assert has_hole_after_data or (allow_pending and data is None and hole == start), (label, hole)
    else:
        assert (data, hole) == (None, start), (label, data, hole)
    assert seek(rd, SIZE, os.SEEK_DATA) is None
    assert seek(rd, SIZE, os.SEEK_HOLE) is None
    return expected_data and data is None and hole == start


def exercise_file(root, label, mapped, allow_pending):
    mode = 'mmap' if mapped else 'pwrite'
    target = root / mode
    with ExitStack() as stack:
        fd = os.open(target, os.O_CREAT | os.O_RDWR | os.O_EXCL, 0o600)
        stack.callback(os.close, fd)
        rd = os.open(target, os.O_RDONLY)
        stack.callback(os.close, rd)
        os.ftruncate(fd, SIZE)
        os.fsync(fd)
        zeros = bytes(len(PAYLOAD))
        observe(label + '/initial', rd, START, zeros, False)
        if mapped:
            mapping = stack.enter_context(mmap.mmap(fd, SIZE, flags=mmap.MAP_SHARED,
                                                    prot=mmap.PROT_READ | mmap.PROT_WRITE))
            mapping[START:START + len(PAYLOAD)] = PAYLOAD
        else:
            assert os.pwrite(fd, PAYLOAD, START) == len(PAYLOAD)
        pending = observe(label + '/dirty', rd, START, PAYLOAD, True, allow_pending=allow_pending)
        target.unlink()
        assert os.fstat(rd).st_nlink == 0
        pending_unlinked = observe(label + '/unlinked', rd, START, PAYLOAD, True, allow_pending=allow_pending)
        os.fsync(fd)
        observe(label + '/synced', rd, START, PAYLOAD, True)
        observe(label + '/far-hole', rd, FAR_HOLE, zeros, False)
    return pending, pending_unlinked


def exercise(root, profile, kernel_only):
    for mapped in ((False,) if profile == 'strict' else (False, True)):
        mode = 'mmap' if mapped else 'pwrite'
        label = f'{profile}/{mode}'
        observations = [exercise_file(root, f'{label}/{trial + 1}', mapped, kernel_only)
                        for trial in range(3 if kernel_only else 1)]
        if kernel_only:
            assert any(dirty and unlinked for dirty, unlinked in observations), (label, observations)
            print(f'{label}: stale before sync and across unlink in at least one trial', flush=True)


def compare(cli, scratch, old_writeback):
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='dirty-seek-', dir=scratch) as root:
        work = Path(root)
        ext4 = work / 'ext4'
        ext4.mkdir()
        fs = subprocess.check_output(['findmnt', '-rn', '-T', ext4, '-o', 'FSTYPE'], text=True, timeout=5).strip()
        assert fs == 'ext4', fs
        exercise(ext4, 'ext4', False)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            try:
                pool.seed()
                pool.mount('live', *options)
                exercise(pool.mnt, profile, old_writeback and profile == 'writeback')
                pool.export()
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--expect-kernel-only', action='store_true',
                        help='require the observed stale seeks on writeback before sync')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.expect_kernel_only)
