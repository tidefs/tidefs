# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Observe mounted reclaim slices on a disposable Linux QA guest."""

from contextlib import contextmanager, ExitStack
import os
from pathlib import Path
import re
import subprocess


TRACEFS = Path('/sys/kernel/tracing')
TICK = '<tidefs_posix_filesystem_adapter_daemon::MountedIdleReclaim as tidefs_background_scheduler::BackgroundService>::tick'


def tick_offset(cli):
    output = subprocess.check_output(['nm', '-nC', cli], text=True, timeout=30)
    address, = [int(line.split()[0], 16) for line in output.splitlines()
                if line.endswith(' T ' + TICK) or line.endswith(' t ' + TICK)]
    segments = subprocess.check_output(['readelf', '-Wl', cli], text=True, timeout=30)
    for line in segments.splitlines():
        fields = line.split()
        if fields and fields[0] == 'LOAD' and 'E' in fields[6:-1]:
            offset, base, _, length = map(lambda value: int(value, 16), fields[1:5])
            if base <= address < base + length:
                return offset + address - base
    raise AssertionError(('reclaim symbol outside executable segment', cli, address))


@contextmanager
def capture_reclaim(pool, offset, raw):
    assert re.fullmatch(r'[/a-zA-Z0-9._-]+', str(pool.cli)), pool.cli
    pid = pool.owner.pid
    assert Path(f'/proc/{pid}/exe').resolve() == pool.cli, pid
    group = f'tfs_reclaim_{os.getpid()}'
    instance = TRACEFS / 'instances' / group
    control = TRACEFS / 'uprobe_events'

    def command(text):
        fd = os.open(control, os.O_WRONLY)
        try:
            line = (text + '\n').encode()
            assert os.write(fd, line) == len(line), text
        finally:
            os.close(fd)

    with ExitStack() as cleanup:
        instance.mkdir()
        cleanup.callback(instance.rmdir)
        (instance / 'tracing_on').write_text('0\n')
        (instance / 'trace_clock').write_text('mono\n')
        (instance / 'buffer_size_kb').write_text('64\n')
        for kind, name in (('p', 'enter'), ('r', 'leave')):
            command(f'{kind}:{group}/{name} {pool.cli}:0x{offset:x}')
            cleanup.callback(command, f'-:{group}/{name}')
            event = instance / 'events' / group / name
            # The root FUSE owner's main loop owns this scheduler. Refuse
            # windows without expected work rather than treating them as idle.
            (event / 'filter').write_text(f'common_pid == {pid}\n')
            (event / 'enable').write_text('1\n')
            cleanup.callback((event / 'enable').write_text, '0\n')
        (instance / 'trace').write_text('')
        (instance / 'tracing_on').write_text('1\n')
        try:
            yield
        finally:
            (instance / 'tracing_on').write_text('0\n')
            with raw.open('x') as out:
                out.write((instance / 'trace').read_text())
            for stats in (instance / 'per_cpu').glob('cpu*/stats'):
                assert all(int(n) == 0 for n in re.findall(
                    r'^(?:overrun|commit overrun|dropped events):\s*(\d+)', stats.read_text(), re.M)), stats


def slices(raw):
    result = []
    started = None
    for line in raw.read_text().splitlines():
        match = re.search(r' (\d+)\.(\d{6}): (enter|leave): ', line)
        if match is None:
            continue
        sec, micros, event = match.groups()
        at = int(sec) * 10**9 + int(micros) * 1000
        if event == 'enter':
            assert started is None, line
            started = at
        else:
            assert started is not None and started <= at, line
            result.append((started, at))
            started = None
    # A running slice may straddle trace-off. It cannot be counted as a
    # complete interval. Retain its start separately for offline analysis.
    return result, started
