#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare durable writes and exact direct reads on disposable TideFS pools."""

import argparse
import hashlib
import itertools
import json
import mmap
import os
from pathlib import Path
import random
import secrets
import subprocess as sp
import tempfile
import time

MIB = 1 << 20
UNIT = 128 << 10
FILES = 12
PASSES = 64
GRAINS = {'strict-small': UNIT, 'strict-large': MIB, 'unit-large': MIB}
DATA = [hashlib.shake_256(f'tidefs-unit-timing-{i}'.encode()).digest(MIB) for i in range(FILES)]


def command(*args, env=None):
    p = sp.run(args, env=env, text=True, capture_output=True, timeout=20)
    assert p.returncode == 0, (args, p.returncode, p.stdout, p.stderr)
    return p.stdout


def mounted(point):
    return sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=5).returncode == 0


def run(cli, scratch, mode, round_no):
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_CONTENT_CHUNK_SIZE=str(GRAINS[mode]), TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='14' * 32)
    if mode == 'unit-large':
        env['TIDEFS_EXPERIMENT_CONTENT_UNITS'] = '1'
    with tempfile.TemporaryDirectory(prefix='qa-unit-time-', dir=scratch) as root:
        root = Path(root)
        point = root / 'mount'
        point.mkdir()
        member = root / 'member.img'
        with member.open('xb') as f:
            f.truncate(128 * MIB)
        name = 'qaunit' + secrets.token_hex(5)
        owner = None

        def ctl(*args):
            return command(cli, *args, env=env)

        def mount(phase, readonly=False):
            nonlocal owner
            assert owner is None and not mounted(point)
            log = root / (phase + '.log')
            opts = ['--read-only'] if readonly else []
            with log.open('xb') as out:
                owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                                  '-o', 'noatime', *opts, '--devices', member], env=env,
                                 stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
            end = time.monotonic() + 15
            while owner.poll() is None and time.monotonic() < end:
                if mounted(point):
                    status = sp.run([cli, 'pool', 'status', name], env=env, capture_output=True, timeout=5)
                    if status.returncode == 0:
                        return
                time.sleep(.025)
            raise AssertionError(log.read_text())

        def export():
            nonlocal owner
            ctl('pool', 'export', name)
            assert owner.wait(timeout=10) == 0 and not mounted(point)
            owner = None

        def read_samples(rows):
            fds = []
            samples = []
            try:
                for path in paths:
                    fds.append(os.open(path, os.O_RDONLY | os.O_DIRECT))
                with mmap.mmap(-1, max(length for _, _, length in rows)) as buf:
                    view = memoryview(buf)
                    try:
                        for file, offset, length in rows:
                            with view[:length] as dest:
                                start = time.perf_counter_ns()
                                count = os.preadv(fds[file], [dest], offset)
                                samples.append(time.perf_counter_ns() - start)
                                assert count == length
                                assert dest == DATA[file][offset:offset + length], (file, offset, length)
                    finally:
                        view.release()
            finally:
                for fd in fds:
                    os.close(fd)
            return samples

        try:
            ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
            mount('write')
            paths = [point / f'file-{i:02}' for i in range(FILES)]
            write = []
            start_write = time.perf_counter_ns()
            for path, data in zip(paths, DATA):
                start = time.perf_counter_ns()
                with path.open('xb', buffering=0) as f:
                    assert f.write(data) == len(data)
                    os.fsync(f.fileno())
                write.append(time.perf_counter_ns() - start)
            fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            write_total = time.perf_counter_ns() - start_write
            export()
            start = time.perf_counter_ns()
            mount('read', readonly=True)
            reopen = time.perf_counter_ns() - start
            assert 'ro' in command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').strip().split(',')
            rng = random.Random(round_no)
            order = list(range(FILES))
            rng.shuffle(order)
            # First read after import, then a warmed deterministic mixed stream.
            first = read_samples([(i, 8192, 4096) for i in order])
            rows = []
            for j in range(PASSES):
                rng.shuffle(order)
                for i in order:
                    if j % 4 == 3:
                        edge = rng.randrange(1, 8) * UNIT
                        rows.append((i, edge - 4096, 8192))
                    else:
                        offset = rng.randrange(0, MIB // 4096) * 4096
                        rows.append((i, offset, 4096))
            mixed = read_samples(rows)
            whole = read_samples([(i, 0, MIB) for i in order])
            export()
            with member.open('rb') as image:
                raw = image.read(24 * MIB)
            pos = -1
            witnesses = 0
            while (pos := raw.find(b'VFSCMAN2', pos + 1)) != -1:
                witnesses += raw[pos + 40:pos + 44] == b'NIT2'
            assert witnesses == (FILES if mode == 'unit-large' else 0), (mode, witnesses)
            return dict(mode=mode, round=round_no, write_total_ns=write_total, write_ns=write,
                        reopen_ns=reopen, first_ns=first, mixed_ns=mixed, whole_ns=whole,
                        witnesses=witnesses)
        finally:
            if owner is not None and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=10)
            if mounted(point):
                command('umount', '--lazy', '--no-canonicalize', point)
            assert not mounted(point)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('sha256')
    args = parser.parse_args()
    assert os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert command('findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE').strip() == 'tmpfs'
    assert not any(Path('/run/tidefs').iterdir())
    cli = args.cli.resolve(strict=True)
    assert hashlib.sha256(cli.read_bytes()).hexdigest() == args.sha256
    for n, modes in enumerate(itertools.permutations(GRAINS), 1):
        for mode in modes:
            print(json.dumps(run(cli, args.scratch.resolve(strict=True), mode, n)), flush=True)


if __name__ == '__main__':
    main()
