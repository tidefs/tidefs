# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Shared fixture for mounted overlap tests at the dataset byte limit."""

import ctypes
import json
import mmap
import os
from pathlib import Path
import subprocess
from time import sleep

PAGE = 4096
WIDTH = 2 * PAGE
WHOLE = 128 << 10
CAP = 16 << 20
FIELDS = ('hits', 'misses', 'fills', 'fill_bytes', 'evictions', 'evicted_bytes',
          'refused_fills', 'scan_bypasses', 'window_trims', 'window_trim_bytes')


def sample(pool, *, cache_only=False):
    status = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-only', '--json')) if cache_only else pool.status()
    cache = status['mounted_read_cache']
    assert cache['dataset_limit_bytes'] == CAP
    assert cache['sampling']['sampled_mounts'] == 1 and cache['sampling']['unavailable_mounts'] == 0
    assert cache['buffered_manifest_bytes'] == 0
    now = cache['residency']
    charge = cache['retained_bytes']
    assert charge == now['whole_file_bytes'] + now['window_bytes'] + now['table_bytes'] <= CAP
    return cache['activity'], now, charge


def read(fd, expected, offset=0):
    os.posix_fadvise(fd, offset, len(expected), os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, len(expected), offset) == expected, (fd, offset, len(expected))


def open_reader(stack, pool, name):
    fd = stack.enter_context((pool.mnt / name).open('rb', buffering=0)).fileno()
    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
    return fd


def seed_files(pool, files):
    for name, body in files.items():
        with (pool.mnt / name).open('xb') as writer:
            assert writer.write(body) == len(body)
    subprocess.run(['sync', '-f', pool.mnt], check=True, timeout=120)


class BackingReads:
    def __init__(self, pool, mode, *check_pages):
        self.member = pool.member
        self.io = Path(f'/proc/{pool.owner.pid}/io')
        device = self.member.stat().st_dev
        self.block_stats = (Path(f'/sys/dev/block/{os.major(device)}:{os.minor(device)}/stat')
                            if mode != 'tmpfs' else None)
        self.mode = mode
        self.check_pages = check_pages

    def start(self, label):
        resident = None
        if self.block_stats and label in self.check_pages:
            with self.member.open('rb', buffering=0) as member:
                # Flush only this disposable member, not the guest's other files.
                os.fdatasync(member.fileno())
                if self.mode == 'ext4-cold':
                    with mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_COPY) as mapping:
                        for _ in range(20):
                            os.posix_fadvise(member.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
                            resident, pages = resident_pages(mapping)
                            if resident == 0:
                                break
                            sleep(.05)
                    assert resident == 0, (label, resident, pages)
                else:
                    while member.read(1 << 20):
                        pass
                    with mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_COPY) as mapping:
                        resident, pages = resident_pages(mapping)
                    assert resident == pages, (label, resident, pages)
        return resident, self.counters()

    def counters(self):
        fields = dict(line.split(':') for line in self.io.read_text().splitlines())
        counts = dict(owner_read_bytes=int(fields['read_bytes']), owner_rchar=int(fields['rchar']))
        if self.block_stats:
            counts['guest_block_read_bytes'] = int(self.block_stats.read_text().split()[2]) * 512
        return counts

    def finish(self, start):
        resident, prev = start
        now = self.counters()
        result = {key: value - prev[key] for key, value in now.items()}
        assert all(value >= 0 for value in result.values()), result
        return result | {'resident_member_pages_before_pass': resident}


def resident_pages(mapping):
    size = os.sysconf('SC_PAGE_SIZE')
    assert len(mapping) % size == 0
    pages = (ctypes.c_ubyte * (len(mapping) // size))()
    mincore = ctypes.CDLL(None, use_errno=True).mincore
    mincore.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p)
    mincore.restype = ctypes.c_int
    address = ctypes.addressof(ctypes.c_ubyte.from_buffer(mapping))
    if mincore(address, len(mapping), pages) != 0:
        raise OSError(ctypes.get_errno(), 'mincore')
    return sum(page & 1 for page in pages), len(pages)
