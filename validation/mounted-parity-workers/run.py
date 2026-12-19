#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import statistics
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser()
parser.add_argument('binary', type=Path)
parser.add_argument('expect', choices=['serial', 'workers', 'limits'])
parser.add_argument('--damage', action='store_true')
parser.add_argument('--active-worker-limit', type=int, choices=[0])
parser.add_argument('--host-held', type=int, choices=range(5))
parser.add_argument('--expect-width', type=int, choices=range(5))
parser.add_argument('--cut-owner', action='store_true')
args = parser.parse_args()
if args.expect == 'limits' and args.damage:
    parser.error('--damage is only for the 3+1 serial and workers cases')
if args.active_worker_limit is not None and args.expect != 'serial':
    parser.error('--active-worker-limit=0 requires the serial expectation')
if args.host_held is not None and (args.expect == 'limits' or args.expect_width is None
                                   or args.active_worker_limit is not None or args.damage):
    parser.error('--host-held requires --expect-width and excludes limits, damage, and active worker overrides')
if args.host_held is None and (args.expect_width is not None or args.cut_owner):
    parser.error('--expect-width and --cut-owner require --host-held')
ctl = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
size = 8 * 1024 * 1024
payload = hashlib.shake_256(b'tidefs mounted parity worker fixture').digest(size)
with tempfile.TemporaryDirectory(prefix='tidefs-parity-wave-') as scratch:
    scratch = Path(scratch)
    name = 'qaec' + secrets.token_hex(4)
    members = [scratch / f'member-{n}' for n in range(5 if args.expect == 'limits' or args.host_held is not None else 4)]
    mount = scratch / 'mnt'
    for member in members:
        with member.open('xb') as f:
            f.truncate(128 << 20)
    mount.mkdir()
    log = scratch / 'mount.log'
    child = None

    def mounted():
        return sp.run(['findmnt', '-rn', '-M', mount], stdout=sp.DEVNULL, timeout=8).returncode == 0

    def cli(*row):
        p = sp.run([ctl, *row], env=env, text=True, capture_output=True, timeout=60)
        assert p.returncode == 0, (row, p.stderr, p.stdout)
        return p.stdout

    def wait_ready(process):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and process.poll() is None:
            if mounted():
                try:
                    cli('pool', 'status', name)
                    return
                except AssertionError:
                    pass
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def export():
        cli('pool', 'export', name)
        assert child.wait(timeout=15) == 0
        assert not mounted()

    def threads():
        return sorted(t for c in Path(f'/proc/{child.pid}/task').glob('*/comm')
                      if c.exists() and (t := c.read_text().strip()).startswith('tidefs-parity-'))

    def begin_mount(*flags):
        limit = [] if args.active_worker_limit is None else ['--active-worker-limit', str(args.active_worker_limit)]
        if args.host_held is not None:
            limit = ['--active-worker-limit', '4', '--node-parity-workers', '3']
        with log.open('wb') as out:
            return sp.Popen([ctl, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                            '--mountpoint', mount, *flags, *limit, '--devices', *members],
                            stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=env)

    def write_file(filename, data):
        start = time.monotonic()
        with filename.open('xb') as f:
            assert f.write(data) == len(data)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        return round(1000 * (time.monotonic() - start), 3)

    def limits_case():
        global child
        child = begin_mount()
        wait_ready(child)
        assert not threads()
        files = {}

        def write_and_check(label, expected):
            files[label] = hashlib.shake_256(label.encode()).digest(1 << 20)
            write_file(mount / label, files[label])
            names = threads()
            assert len(names) == expected, (label, names)
            return names

        observed = {'default': write_and_check('default', 2)}
        cli('pool', 'set', name, 'perf.parity-workers=8')
        observed['raised'] = write_and_check('raised', 3)
        cli('pool', 'set', name, 'perf.parity-workers=1')
        assert not threads(), threads()
        observed['reduced'] = write_and_check('reduced', 0)
        cli('pool', 'set', name, 'perf.parity-workers=0')
        export()
        child = begin_mount('--node-parity-workers', '2')
        wait_ready(child)
        observed['recovered_zero'] = write_and_check('recovered-zero', 0)
        cli('pool', 'set', name, 'perf.parity-workers=8')
        observed['node_cap'] = write_and_check('node-cap', 2)
        export()
        child = begin_mount('--read-only')
        wait_ready(child)
        for label, expected in files.items():
            assert (mount / label).read_bytes() == expected, label
        assert not threads(), threads()
        export()
        print(json.dumps({'binary': ctl.name, 'worker_transitions': observed,
                          'durable_files_verified': len(files)}), flush=True)

    held = []
    if args.host_held is not None:
        runtime = Path('/run/tidefs')
        kind = sp.check_output(['findmnt', '-n', '-o', 'FSTYPE', '-M', runtime], text=True, timeout=5).strip()
        assert (os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
                and kind == 'tmpfs' and not list(runtime.iterdir())), 'expected empty private /run/tidefs tmpfs'
        roster = runtime / 'worker-slots'
        roster.mkdir(mode=0o755)
        (roster / 'limit').write_text('4\n')
        for slot in range(4):
            with (roster / f'slot-{slot}').open('xb'):
                pass
        for slot in range(args.host_held):
            f = (roster / f'slot-{slot}').open('rb')
            held.append(f)
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def cpu():
        return [int(field) for field in Path('/proc/stat').read_text().splitlines()[0].split()[1:9]]

    try:
        cli('pool', 'create', name, '--file-devices', '--no-mount',
            '--redundancy', 'erasure=3+2' if len(members) == 5 else 'erasure=3+1',
            '--devices', *members)
        if args.expect == 'limits':
            limits_case()
            raise SystemExit(0)
        child = begin_mount()
        wait_ready(child)
        assert not threads()
        if args.host_held is not None:
            cli('pool', 'set', name, 'perf.parity-workers=8')
        filename = mount / 'content'
        before = cpu()
        write_sync = write_file(filename, payload)
        delta = [right - left for left, right in zip(before, cpu())]
        steal_fraction = round(delta[7] / max(1, sum(delta)), 4)
        names = threads()
        expected = args.expect_width if args.host_held is not None else (2 if args.expect == 'workers' else 0)
        assert len(names) == expected, (expected, names)
        if args.cut_owner:
            child.kill()
            assert child.wait(timeout=15) == -9
            sp.run(['umount', mount], check=True, timeout=10)
        else:
            export()
        child = begin_mount('--read-only')
        wait_ready(child)
        assert not threads()
        samples = []
        fd = os.open(filename, os.O_RDONLY | os.O_DIRECT)
        try:
            with mmap.mmap(-1, 1 << 20) as buf:
                for offset in range(0, size, len(buf)):
                    start = time.monotonic()
                    assert os.preadv(fd, [buf], offset) == len(buf)
                    samples.append(round(1000 * (time.monotonic() - start), 3))
                    assert buf[:] == payload[offset:offset + len(buf)]
                assert not threads(), threads()
                if args.damage:
                    # Change one byte of the first systematic shard. Its
                    # raw record and receipted digest are left unchanged.
                    needle = payload[2333:2397]
                    positions = []
                    for member in members:
                        with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                            pos = media.find(needle)
                            if pos != -1:
                                assert media.find(needle, pos + 1) == -1
                                positions.append((member, pos))
                    assert len(positions) == 1, positions
                    member, pos = positions[0]
                    with member.open('r+b', buffering=0) as f:
                        assert os.pwrite(f.fileno(), bytes([needle[0] ^ 0x80]), pos) == 1
                        os.fsync(f.fileno())
                        try:
                            try:
                                os.preadv(fd, [buf], 0)
                            except OSError as error:
                                assert error.errno == errno.EIO, error
                            else:
                                raise AssertionError('strict read accepted a damaged raw shard')
                        finally:
                            assert os.pwrite(f.fileno(), needle[:1], pos) == 1
                            os.fsync(f.fileno())
                    assert os.preadv(fd, [buf], 0) == len(buf)
                    assert buf[:] == payload[:len(buf)]
        finally:
            os.close(fd)
        export()
        if args.host_held is not None:
            for slot in range(args.host_held, 4):
                with (roster / f'slot-{slot}').open('rb') as free:
                    fcntl.flock(free, fcntl.LOCK_EX | fcntl.LOCK_NB)
        print(json.dumps({'binary': str(ctl), 'write_workers': names, 'write_sync_ms': write_sync,
                          'read_median_ms': statistics.median(samples), 'range_reads_ms': samples,
                          'damage_tested': args.damage, 'held': args.host_held, 'owner_cut': args.cut_owner,
                          'steal_fraction': steal_fraction}), flush=True)
    except Exception:
        if log.exists(): print(log.read_text(), flush=True)
        raise
    finally:
        if child is not None and child.poll() is None:
            p = sp.run([ctl, 'pool', 'export', name], env=env, capture_output=True, timeout=15)
            if p.returncode == 0:
                child.wait(timeout=15)
            else:
                child.kill()
                child.wait(timeout=10)
        if mounted():
            sp.run(['umount', mount], check=True, timeout=10)
        for f in held:
            f.close()
