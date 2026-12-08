#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check and time checksum readback through a local Linux FUSE owner."""

import argparse
from contextlib import ExitStack
import fcntl
import json
import os
from pathlib import Path
import random
import secrets
import signal
import statistics
import subprocess as sp
import tempfile
import time


def trial(cli, scratch, cap, expected, stop, mib=12):
    payload = random.Random(2421).randbytes(1 << 20) * mib + b'last'
    env = os.environ | {'TIDEFS_ROOT_AUTHENTICATION_KEY_HEX': '42' * 32}
    env.pop('LD_PRELOAD', None)
    name = 'qacs' + secrets.token_hex(4)

    def ctl(*args):
        proc = sp.run([cli, 'pool', *args], env=env, capture_output=True, timeout=30)
        assert proc.returncode == 0, (args, proc.stdout, proc.stderr)

    def mounted():
        targets = sp.check_output(['findmnt', '-rn', '-o', 'TARGET'], text=True, timeout=5)
        return str(mountpoint) in targets.splitlines()

    with tempfile.TemporaryDirectory(prefix='checksum-workers-', dir=scratch) as root:
        row = Path(root)
        member, mountpoint = row / 'member', row / 'mnt'
        log = row / 'owner.log'
        owner = None

        def start(*options):
            args = [] if cap is None else ['--active-worker-limit', str(cap)]
            with log.open('ab') as output:
                proc = sp.Popen([cli, 'pool', 'mount', name, mountpoint, *args,
                                 *options, '--devices', member], env=env,
                                stdin=sp.DEVNULL, stdout=output, stderr=sp.STDOUT)
            return proc

        def wait_until_mounted(proc):
            deadline = time.monotonic() + 15
            while proc.poll() is None and time.monotonic() < deadline:
                if mounted():
                    status = sp.run([cli, 'pool', 'status', name], env=env,
                                    capture_output=True, timeout=5)
                    if status.returncode == 0:
                        return
                time.sleep(.025)
            raise AssertionError(log.read_text())

        def workers():
            names = []
            for path in Path(f'/proc/{owner.pid}/task').glob('*/comm'):
                try:
                    value = path.read_text().strip()
                except FileNotFoundError:
                    continue
                if value.startswith('tidefs-csum-'):
                    names.append(value)
            return sorted(names)

        mountpoint.mkdir()
        with member.open('xb') as f:
            f.truncate(512 << 20)
        try:
            ctl('create', name, '--file-devices', '--no-mount', '--devices', member)
            ctl('set', name, 'compression.algorithm=zstd', '--devices', member)
            owner = start()
            wait_until_mounted(owner)
            assert not workers()
            path = mountpoint / 'payload'
            with path.open('xb', buffering=0) as f:
                started = time.monotonic()
                assert f.write(payload) == len(payload)
                syncing = time.monotonic()
                os.fsync(f.fileno())
                file_ms = (time.monotonic() - syncing) * 1000
            directory = os.open(mountpoint, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
            pair_ms = (time.monotonic() - started) * 1000
            names = workers()
            assert names == [f'tidefs-csum-{i}' for i in range(expected)], names
            if stop == 'kill':
                owner.kill()
                assert owner.wait(timeout=10) == -signal.SIGKILL
                sp.run(['umount', '--lazy', '--no-canonicalize', mountpoint], check=True, timeout=10)
            else:
                ctl('export', name)
                assert owner.wait(timeout=20) == 0
            assert not mounted()
            owner = start('--read-only')
            wait_until_mounted(owner)
            assert path.read_bytes() == payload
            ctl('export', name)
            assert owner.wait(timeout=20) == 0 and not mounted()
            row = dict(binary=cli.name, cap=cap, workers=names, stop=stop, mib=mib,
                       fsync_ms=round(file_ms, 3), write_sync_ms=round(pair_ms, 3))
            print(json.dumps(row), flush=True)
            return file_ms, pair_ms
        except BaseException:
            if log.exists():
                print(log.read_text(), flush=True)
            raise
        finally:
            if owner and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=10)
            if mounted():
                sp.run(['umount', '--lazy', '--no-canonicalize', mountpoint], check=True, timeout=10)


def spare_slot_trials(binaries, scratch):
    runtime = Path('/run/tidefs')
    if (os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt')
            or sp.check_output(['findmnt', '-rn', '-M', runtime, '-o', 'FSTYPE'],
                               text=True, timeout=5).strip() != 'tmpfs'):
        raise ValueError('mount a fresh private tmpfs at /run/tidefs')
    directory = runtime / 'worker-slots'
    directory.mkdir(mode=0o755)
    (directory / 'limit').write_text('4\n')
    slots = [directory / f'slot-{i}' for i in range(4)]
    for slot in slots:
        slot.touch(exist_ok=False)

    def run(label, occupied, expected, stop='export'):
        with ExitStack() as held:
            for slot in slots[:occupied]:
                file = held.enter_context(slot.open('rb'))
                fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
            print(json.dumps({'build': label, 'occupied_host_slots': occupied}), flush=True)
            trial(binaries[label], scratch, 4, expected, stop)
            # After the owner exits no slot used by a batch may remain busy.
            for slot in slots[occupied:]:
                with slot.open('rb') as file:
                    fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)

    for order in [('before', 'after'), ('after', 'before'), ('before', 'after')]:
        for label in order:
            run(label, 2, 2 if label == 'after' else 0)
    run('after', 1, 3, 'kill')
    run('after', 3, 0)
    run('after', 0, 4)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--spare-slots', action='store_true',
                      help='compare readback while host slots are occupied')
    mode.add_argument('--demand-sizing', action='store_true',
                        help='compare four versus two workers for the 1 MiB batch')
    args = parser.parse_args()
    if os.geteuid() != 0 or len(os.sched_getaffinity(0)) < 4:
        parser.error('run as root on a disposable Linux FUSE guest with at least four CPUs')
    if Path('/run/tidefs/worker-slots').exists():
        parser.error('run in a private mount namespace without a host worker-slot policy')
    binaries = {'before': args.baseline.resolve(strict=True),
                'after': args.candidate.resolve(strict=True)}
    scratch = args.scratch.resolve(strict=True)
    if args.spare_slots:
        spare_slot_trials(binaries, scratch)
        raise SystemExit(0)
    if args.demand_sizing:
        for order in [('before', 'after'), ('after', 'before'), ('before', 'after')]:
            for label in order:
                trial(binaries[label], scratch, None, 2 if label == 'after' else 4,
                      'export', mib=1)
            for label in reversed(order):
                trial(binaries[label], scratch, None, 4, 'export')
        trial(binaries['after'], scratch, 0, 0, 'export', mib=1)
        trial(binaries['after'], scratch, 2, 2, 'kill')
        trial(binaries['after'], scratch, None, 2, 'kill', mib=1)
        raise SystemExit(0)
    results = {label: [] for label in binaries}
    for order in [('before', 'after'), ('after', 'before'), ('before', 'after')]:
        for label in order:
            results[label].append(trial(binaries[label], scratch, 2,
                                        2 if label == 'after' else 0, 'export'))
    for label, rows in results.items():
        print(label, 'median ms', [round(statistics.median(col), 3) for col in zip(*rows)])
    for cap, expected, stop in [(2, 2, 'kill'), (0, 0, 'export'), (None, 4, 'export')]:
        trial(binaries['after'], scratch, cap, expected, stop)
