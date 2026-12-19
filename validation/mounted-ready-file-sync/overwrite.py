#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count publications and member traffic before and during explicit file sync."""

import argparse
from collections import defaultdict
import errno
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

from run import EVENT, FSYNC, REPLY, REQUEST, SELECTOR, WRITE

GRAIN = 128 << 10
GUARD = b'independent committed guard'
COPY_OFFSETS = {282624, 286720, 290816}


def command(*args, env=None):
    p = sp.run(args, env=env, stdin=sp.DEVNULL, capture_output=True, timeout=30)
    if p.returncode:
        raise RuntimeError(f'{args}: {p.stderr.decode(errors="replace")}')
    return p.stdout.decode().strip()


def count(trace, inode, turns):
    requests = {}
    replies = set()
    generations = defaultdict(list)
    active = None
    for kind, unique, node, arg, value in EVENT.iter_unpack(trace.read_bytes()):
        if kind == REQUEST:
            assert unique and unique not in requests, (kind, unique, node, arg)
            requests[unique] = (node, arg)
            active = unique
        elif kind == REPLY and unique:
            assert unique in requests and unique not in replies and value == 1, (unique, arg, value)
            if requests[unique] in ((inode, WRITE), (inode, FSYNC)):
                assert arg == 0, (unique, arg)
            replies.add(unique)
        elif kind == SELECTOR:
            generations[value].append((active, arg))
    # The workload inode has seed writes too. Take exactly the final
    # sequence, then check every request and each selector copy in it.
    want = [op for writes in turns for op in [WRITE] * writes + [FSYNC]]
    got = [(u, op) for u, (node, op) in requests.items() if node == inode and op in (WRITE, FSYNC)]
    tail = got[-len(want):]
    assert [op for _, op in tail] == want and all(u in replies for u, _ in tail), tail
    in_window = {u for u, _ in tail}
    selected = defaultdict(int)
    for gen, writes in generations.items():
        ids = {u for u, _ in writes}
        if not ids & in_window:
            continue
        assert len(writes) == 3 and len(ids) == 1 and {off for _, off in writes} == COPY_OFFSETS, (gen, writes)
        selected[ids.pop()] += 1
    start = 0
    rows = []
    for writes in turns:
        rows.append(dict(write_selects=sum(selected[u] for u, _ in tail[start:start+writes]),
                         sync_selects=selected[tail[start+writes][0]]))
        start += writes + 1
    assert sum(row['sync_selects'] for row in rows) >= len(turns), rows
    return rows


def body(index):
    return hashlib.shake_256(f'superseded/{index}'.encode()).digest(GRAIN)


def counters(device):
    values = tuple(map(int, (Path('/sys/class/block') / device.name / 'stat').read_text().split()))
    assert len(values) >= 17
    return dict(write_ios=values[4], write_bytes=values[6] * 512, in_flight=values[8], flushes=values[15])


def difference(a, b):
    assert not a['in_flight'] and not b['in_flight'], (a, b)
    assert all(b[k] >= a[k] for k in a)
    return {k: b[k] - a[k] for k in a if k != 'in_flight'}


def run(args, repetition, widths):
    with tempfile.TemporaryDirectory(prefix='qasuperseded', dir=args.scratch) as root:
        root = Path(root)
        name = 'superseded' + secrets.token_hex(5)
        point = root / 'mount'
        point.mkdir()
        image, log, trace = [root / p for p in ('member', 'owner.log', 'trace')]
        with image.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 256 << 20)
            os.fsync(f.fileno())
        env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(GRAIN))
        device = Path(command('losetup', '--find', '--show', image))
        owner = None

        def ctl(*argv):
            return command(args.cli, *argv, env=env)

        def mount(readonly=False):
            nonlocal owner
            flags = ['--read-only'] if readonly else []
            options = env if readonly else dict(env, LD_PRELOAD=str(args.shim),
                                                READY_SYNC_TRACE=str(trace), READY_SYNC_MEMBER=str(device))
            with log.open('ab') as out:
                owner = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                                  '--mountpoint', point, '--coherency', 'writeback', '-o', 'noatime',
                                  *flags, '--devices', device], env=options, stdin=sp.DEVNULL, stdout=out, stderr=out)
            end = time.monotonic() + 20
            while time.monotonic() < end and owner.poll() is None:
                if point.is_mount():
                    status = sp.run([args.cli, 'pool', 'status', name], env=env, capture_output=True, timeout=5)
                    if status.returncode == 0:
                        if readonly:
                            options = command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS')
                            assert 'ro' in options.split(',')
                        return
                time.sleep(.025)
            raise AssertionError('ordinary mounted owner not ready')

        path = point / 'file'
        try:
            command('udevadm', 'settle', '--timeout=10')
            # A fresh loop can be probed by udev. Only the exact lock refusal
            # precedes every member write; all other errors end the test.
            for attempt in range(10):
                created = sp.run([args.cli, 'pool', 'create', name, '--no-mount', '--zero', '--devices', device],
                                 env=env, stdin=sp.DEVNULL, capture_output=True, text=True, timeout=30)
                if created.returncode == 0:
                    break
                expected_error = f'tidefsctl: pool create failed: device {device} is locked by another holder'
                if created.stderr.strip() != expected_error or attempt == 9:
                    raise RuntimeError(created.stderr.strip())
                time.sleep(.1)
            mount()
            seed = body(0) + body(-1)
            for p, data in [(path, seed), (point / 'guard', GUARD)]:
                with p.open('xb', buffering=0) as f:
                    assert f.write(data) == len(data)
                    os.fsync(f.fileno())
            fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            ctl('snapshot', 'create', f'{name}@before')
            inode = path.stat().st_ino
            num = 0
            media = []
            out = os.open(path, os.O_RDWR)
            view = None
            cut = False
            try:
                view = os.open(path, os.O_RDONLY)
                for width in widths:
                    before = counters(device)
                    for _ in range(width):
                        num += 1
                        assert os.pwrite(out, body(num), 0) == GRAIN
                    buffered = counters(device)
                    os.fsync(out)
                    durable = counters(device)
                    assert os.pread(view, GRAIN, 0) == body(num)
                    media.append(dict(width=width, before_sync=difference(before, buffered),
                                      during_sync=difference(buffered, durable)))
                # No dirty close or export may rescue the acknowledged contents.
                owner.kill()
                assert owner.wait(timeout=15) == -9
                owner = None
                cut = True
                command('umount', '--lazy', '--no-canonicalize', point)
            finally:
                for fd in (view, out):
                    if fd is None:
                        continue
                    try:
                        os.close(fd)
                    except OSError as error:
                        if not cut or error.errno != errno.ENOTCONN:
                            raise
            counted = count(trace, inode, widths)
            mount(readonly=True)
            assert sorted(p.name for p in point.iterdir()) == ['file', 'guard']
            assert path.read_bytes() == body(num) + body(-1)
            assert (point / 'guard').read_bytes() == GUARD
            snapshot = sp.run([args.cli, 'snapshot', 'extract', f'{name}@before', '/file'],
                              env=env, stdin=sp.DEVNULL, capture_output=True, check=True, timeout=30)
            assert snapshot.stdout == seed
            ctl('pool', 'export', name, '--devices', device)
            assert owner.wait(timeout=15) == 0
            owner = None
            print(json.dumps(dict(repetition=repetition, cold_exact=True,
                                  turns=[a | b for a, b in zip(media, counted, strict=True)])), flush=True)
        except BaseException:
            if owner is not None:
                print(f'owner exit: {owner.poll()}', flush=True)
            if trace.exists():
                print(list(EVENT.iter_unpack(trace.read_bytes()))[-15:], flush=True)
            if log.exists():
                print(log.read_text()[-5000:], flush=True)
            raise
        finally:
            if owner is not None and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=15)
            if point.is_mount():
                command('umount', '--lazy', '--no-canonicalize', point)
            assert Path(command('losetup', '-n', '-O', 'BACK-FILE', device)) == image
            command('losetup', '-d', device)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument('shim', type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument('scratch', type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument('--qa-guest', required=True, help='expected disposable Linux guest hostname')
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.uname().nodename == args.qa_guest
    assert os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert command('stat', '-f', '-c', '%T', '/run') == 'tmpfs'
    assert Path('/run/tidefs').stat().st_dev == Path('/run').stat().st_dev
    assert args.scratch.parent == Path('/tmp') and args.scratch.name.startswith('tf-superseded.')
    assert args.scratch.stat().st_mode & 0o777 == 0o700
    assert not list(Path('/sys/fs/fuse/connections').iterdir()) and not command('losetup', '-a')
    for i, pair in enumerate([(1, 8), (8, 1), (1, 8)]):
        run(args, i, pair * 4)
    assert not list(Path('/sys/fs/fuse/connections').iterdir()) and not command('losetup', '-a')


if __name__ == '__main__':
    main()
