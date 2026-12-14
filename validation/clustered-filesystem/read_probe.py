#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Identical QD1 direct reads and warm namespace probes for two real mounts."""
from contextlib import ExitStack
import errno
import json
import mmap
import os
from pathlib import Path
import sys
import time

from seed import DATA, durable, require

SIBLINGS = {f'sibling-{n:02}': bytes([n + 1]) * 4032 for n in range(13)}
FILES = {'source': DATA, **SIBLINGS}


def verify(mount):
    require(sorted(os.listdir(mount)) == sorted(FILES), 'wrong namespace')
    for name, body in FILES.items():
        require((mount / name).read_bytes() == body, f'wrong cold bytes for {name}')


def measure(label, count, warm, probe):
    for i in range(warm):
        probe(i)
    samples = []
    start = time.monotonic_ns()
    for i in range(count):
        before = time.monotonic_ns()
        probe(i)
        samples.append(time.monotonic_ns() - before)
    elapsed = time.monotonic_ns() - start
    ordered = sorted(samples)
    print('READ-REFERENCE ' + json.dumps(dict(workload=label, count=count,
          per_second=count * 1e9 / elapsed, p95_us=ordered[(95 * count - 1) // 100] / 1000)), flush=True)


def benchmark(mount):
    rows = sorted(FILES.items())
    with ExitStack() as stack, mmap.mmap(-1, 4096) as page:
        fds = []
        for name, body in rows:
            fd = os.open(mount / name, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
            stack.callback(os.close, fd)
            fds.append((fd, body))

        def read(i):
            fd, body = fds[i % len(fds)]
            got = os.preadv(fd, [page], 0)
            require(got == len(body) and page[:got] == body, 'direct read changed bytes or EOF')

        measure('direct-read-4k', 8192, 128, read)

    names = [name for name, _ in rows]
    def namespace(i):
        name, body = rows[i % len(rows)]
        require(os.stat(mount / name).st_size == len(body), 'wrong size')
        try:
            os.stat(mount / 'absent')
        except OSError as error:
            require(error.errno == errno.ENOENT, f'wrong absent result: {error}')
        else:
            raise AssertionError('absent name appeared')
        require(sorted(os.listdir(mount)) == names, 'listing changed')

    measure('stat-miss-list', 2048, 64, namespace)


if __name__ == '__main__':
    mode, raw_mount = sys.argv[1:]
    mount = Path(raw_mount)
    require(mount.is_mount(), 'need a mounted filesystem')
    if mode == 'seed':
        require(not list(mount.iterdir()), 'refusing nonempty seed mount')
        for name, body in FILES.items():
            durable(mount / name, body)
        fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    elif mode == 'verify':
        verify(mount)
    elif mode == 'time':
        benchmark(mount)
    else:
        raise ValueError(mode)
