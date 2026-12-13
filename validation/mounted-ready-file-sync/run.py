#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count publications that a no-wait ready-FSYNC prefix might avoid."""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess as sp
import tempfile
from threading import Barrier
import time


REQUEST, REPLY, SELECTOR = 1, 2, 3
FSYNC, WRITE, SENTINEL = 20, 16, 0
EVENT = struct.Struct('<5Q')


def census(trace, inodes, count):
    owners, replies = {}, set()
    generations = defaultdict(list)
    frames = []
    active = SENTINEL
    for kind, unique, inode, arg, value in EVENT.iter_unpack(trace.read_bytes()):
        if kind == REQUEST:
            if unique != SENTINEL:
                assert unique not in owners
                owners[unique] = (inode, arg)
            active = unique
            frames.append((unique, inode, arg, value))
        elif kind == REPLY and unique:
            assert unique in owners and unique not in replies and value == 1, (unique, arg, value)
            if owners[unique][1] == FSYNC:
                assert arg == 0, (unique, arg)
            replies.add(unique)
        elif kind == SELECTOR:
            generations[value].append((active, arg))
    selected = defaultdict(set)
    for gen, writes in generations.items():
        # Do not mistake a witness repair, partial write or unrelated
        # publication for two selecting writes charged to this call.
        ids = {unique for unique, _ in writes}
        slots = {off for _, off in writes}
        if len(ids) == 1 and len(writes) == 3 and slots == {282624, 286720, 290816}:
            selected[ids.pop()].add(gen)
    first_write = next(i for i, (_, ino, op, _) in enumerate(frames) if op == WRITE and ino in inodes)
    frames = frames[first_write:]
    syncs = [f for f in frames if f[2] == FSYNC and f[1] in inodes]
    assert len(syncs) == count and all(f[0] in replies for f in syncs), syncs
    bounded_prefixes = []
    after = Counter()
    ready = 0
    upto = max(i for i, f in enumerate(frames) if f in syncs) + 1
    frames = frames[:upto]
    for i, (unique, ino, op, readable) in enumerate(frames[:-1]):
        if op == FSYNC and ino in inodes and readable:
            ready += 1
            after[frames[i+1][2]] += 1
    prefix = []
    for f in frames:
        unique, ino, op, readable = f
        if op == FSYNC and ino in inodes:
            if prefix and (not prefix[-1][3] or len(prefix) == 4 or any(p[1] == ino for p in prefix)):
                bounded_prefixes.append(prefix)
                prefix = []
            prefix.append(f)
        elif prefix:
            bounded_prefixes.append(prefix)
            prefix = []
    if prefix:
        bounded_prefixes.append(prefix)
    assert sum(map(len, bounded_prefixes)) == count
    savings = sum(max(0, sum(len(selected[f[0]]) for f in p) - 1) for p in bounded_prefixes if len(p) > 1)
    publishers = sum(bool(selected[f[0]]) for f in syncs)
    assert all(len(selected[f[0]]) <= 1 for f in syncs)
    return dict(syncs=count, ready_before_next_sample=ready, next_op=dict(after),
                widths=dict(Counter(map(len, bounded_prefixes))), publishers=publishers,
                no_selection=count - publishers, possible_publication_savings=savings,
                in_window_selectors=sum(len(selected[f[0]]) for f in frames),
                unclassified_generations=len(generations) - sum(map(len, selected.values())))


def run(args):
    with tempfile.TemporaryDirectory(prefix='ready-file-sync.', dir=args.scratch) as root:
        base = Path(root)
        point = base / 'mount'
        point.mkdir()
        member, log, trace, gate = [base / p for p in ('member', 'owner.log', 'trace', 'gate')]
        with member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 256 << 20)
            os.fsync(f.fileno())
        env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE='65536')
        name = 'readyfilesync'
        owner = None

        def ctl(*argv):
            return sp.run([args.cli, 'pool', *argv], env=env, stdin=sp.DEVNULL, capture_output=True,
                          check=True, timeout=30)

        def mount(readonly=False):
            nonlocal owner
            flags = ['--read-only'] if readonly else []
            options = env if readonly else dict(env, LD_PRELOAD=str(args.shim),
                                                READY_SYNC_TRACE=str(trace), READY_SYNC_MEMBER=str(member))
            if args.mode == 'held' and not readonly:
                options['READY_SYNC_GATE'] = str(gate)
            with log.open('ab') as out:
                owner = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                                  point, '-o', 'noatime', *flags, '--devices', member],
                                 env=options, stdin=sp.DEVNULL, stdout=out, stderr=out)
            end = time.monotonic() + 15
            while not point.is_mount():
                assert owner.poll() is None and time.monotonic() < end
                time.sleep(.025)

        def sync_dir():
            fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)

        files = args.clients if args.mode == 'held' else 24
        paths = [point / f'entry-{i:02}' for i in range(files)]
        payloads = [hashlib.shake_256(f'file-{i}'.encode()).digest(65536) for i in range(files)]
        start = Barrier(args.clients)
        ready = Barrier(args.clients, action=gate.touch)

        def writer(indices):
            start.wait(timeout=10)
            for i in indices:
                with paths[i].open('r+b', buffering=0) as f:
                    assert f.write(payloads[i]) == len(payloads[i])
                    if args.mode == 'held':
                        ready.wait(timeout=15)
                    os.fsync(f.fileno())

        try:
            ctl('create', name, '--no-mount', '--file-devices', '--devices', member)
            mount()
            for p in paths:
                p.touch(exist_ok=False)
            guard = point / 'guard'
            with guard.open('wb', buffering=0) as f:
                assert f.write(b'unchanged') == 9
                os.fsync(f.fileno())
            sync_dir()
            inodes = {p.stat().st_ino for p in paths}
            assert len(inodes) == files
            with ThreadPoolExecutor(args.clients) as workers:
                work = [workers.submit(writer, range(i, files, args.clients)) for i in range(args.clients)]
                for one in work:
                    one.result(timeout=60)
            # The cut only follows successful file syncs. No export or final
            # directory sync can rescue missing file data in this oracle.
            owner.kill()
            assert owner.wait(timeout=15) == -9
            owner = None
            sp.run(['umount', '--lazy', '--no-canonicalize', point], check=True, timeout=10)
            stats = census(trace, inodes, files)
            if args.mode == 'held':
                assert not gate.exists() and stats['ready_before_next_sample'] >= 1
                assert any(width > 1 for width in stats['widths']), stats
            mount(readonly=True)
            assert {p.name for p in point.iterdir()} == {p.name for p in paths} | {'guard'}
            for _ in range(2):
                assert guard.read_bytes() == b'unchanged'
                for path, data in zip(paths, payloads):
                    assert path.read_bytes() == data, path
            ctl('export', name)
            assert owner.wait(timeout=15) == 0
            owner = None
            print(json.dumps(dict(mode=args.mode, clients=args.clients, **stats)), flush=True)
        except BaseException:
            if log.exists():
                print(log.read_text()[-5000:], flush=True)
            raise
        finally:
            if owner is not None and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=15)
            if point.is_mount():
                sp.run(['umount', '--lazy', '--no-canonicalize', point], check=True, timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument('shim', type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument('scratch', type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument('mode', choices=['held', 'ordinary'])
    parser.add_argument('clients', type=int, choices=[1, 2, 4, 8])
    args = parser.parse_args()
    assert args.mode != 'held' or args.clients == 2
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    run(args)
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
