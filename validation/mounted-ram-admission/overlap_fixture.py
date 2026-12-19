# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Shared fixture for mounted overlap tests at the dataset byte limit."""

import json
import os
import subprocess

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
