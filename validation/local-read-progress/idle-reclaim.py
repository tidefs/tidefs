#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold an idle reclaim manifest read while a mounted dataset syncs."""

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import ExitStack
import mmap
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, mounted, require_private_runtime

WITNESS = b"idle-reclaim-only first retired chunk"
PAYLOAD = WITNESS + bytes(range(251)) * 4096
UPDATE = b'idle reclaim overlap survived' * 4096
ATTACHED_PREFIX = b'child only: anchor for the signed manifest'
ATTACHED_BYTES = ATTACHED_PREFIX + bytes(range(241)) * 1024


def wait_for(path, owner, timeout=10):
    deadline = time.monotonic() + timeout
    while not path.exists():
        assert owner.poll() is None, owner.returncode
        assert time.monotonic() < deadline, f'idle reclaim read did not reach {path}'
        time.sleep(.005)


def chunk_key(member, witness):
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        body = media.find(witness)
        assert body >= 140 and media.find(witness, body + 1) == -1
        assert media[body - 44:body - 36] == b'VFSCHNK1'
        assert media[body - 140:body - 132] == b'VLOSREC1'
        return media[body - 84:body - 52]


def retired(member, key):
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        at = media.find(b'VLOSREC1')
        while at >= 0:
            if (at + 96 <= len(media) and media[at + 12:at + 14] == b'\x60\0'
                    and media[at + 10:at + 12] == b'\x03\0'
                    and media[at + 56:at + 88] == key):
                return True
            at = media.find(b'VLOSREC1', at + 8)
    return False


def main(cli, scratch, mode, overlap):
    attached = mode in ('attached', 'attached-replace')
    replacement = mode == 'attached-replace'
    require_private_runtime()
    configure('one')
    work = Path(tempfile.mkdtemp(prefix='idle-reclaim-progress-', dir=scratch))
    print('fixture:', work, flush=True)
    pool = Pool(cli, work / 'pool', b'g')
    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        pool.seed()
        arm, ready, release = (work / name for name in ('arm', 'ready', 'release'))
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        cleanup.callback(os.close, gate)
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        manifest_key = work / 'manifest-key'
        if attached:
            pool.env['TIDEFS_TEST_IDLE_MANIFEST_KEY'] = str(manifest_key)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MANIFEST='idle-envelope',
                        TIDEFS_TEST_STALL_MEMBER=str(pool.member), TIDEFS_TEST_STALL_ARM=str(arm),
                        TIDEFS_TEST_STALL_READY=str(ready), TIDEFS_TEST_STALL_RELEASE=str(release))
        pool.mount('idle-envelope', '--options', 'noatime')
        child = pool.mnt / 'child'
        pool.ctl('dataset', 'create', 'filesystem', pool.name + '/child')
        assert mounted(child)
        cleanup.callback(lambda: sp.run(['umount', '-l', child], check=True, timeout=10) if mounted(child) else None)
        reclaim_dir = child if attached else pool.mnt
        if attached:
            with (child / 'anchor').open('xb', buffering=0) as writer:
                assert writer.write(ATTACHED_BYTES) == len(ATTACHED_BYTES)
                os.fsync(writer.fileno())
            manifest_key.write_bytes(chunk_key(pool.member, ATTACHED_PREFIX))
        dead = reclaim_dir / 'dead'
        with dead.open('xb', buffering=0) as writer:
            assert writer.write(PAYLOAD) == len(PAYLOAD)
            os.fsync(writer.fileno())
        target = (child if mode == 'disjoint' else pool.mnt) / 'survivor'
        with target.open('xb', buffering=0) as writer:
            assert writer.write(b'old') == 3
            os.fsync(writer.fileno())
        key = chunk_key(pool.member, WITNESS)
        assert not retired(pool.member, key)
        arm.touch(exist_ok=False)
        dead.unlink()
        directory = os.open(reclaim_dir, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        wait_for(ready, pool.owner)

        def sync_target():
            if replacement:
                pool.ctl('filesystem', 'unmount', pool.name + '/child')
                assert not mounted(child)
                pool.ctl('filesystem', 'mount', pool.name + '/child', str(child), '--read-only')
                assert mounted(child) and os.statvfs(child).f_flag & os.ST_RDONLY
            with target.open('r+b', buffering=0) as writer:
                assert os.pwrite(writer.fileno(), UPDATE, 0) == len(UPDATE)
                os.fsync(writer.fileno())

        with ThreadPoolExecutor(max_workers=1) as threads:
            sync = threads.submit(sync_target)
            try:
                try:
                    sync.result(timeout=3)
                    completed = True
                except TimeoutError:
                    completed = False
                assert completed == overlap, (mode, completed, overlap)
            finally:
                assert os.write(gate, b'g') == 1
            sync.result(timeout=15)

        if replacement:
            # Give the same worker several turns with the read-only replacement.
            # Detach left the exact old retirement obligation pending.
            assert not dead.exists() and (child / 'anchor').read_bytes() == ATTACHED_BYTES
            time.sleep(1.5)
            assert not retired(pool.member, key)
            pool.ctl('filesystem', 'unmount', pool.name + '/child')
            pool.ctl('filesystem', 'mount', pool.name + '/child', str(child))
            assert not os.statvfs(child).f_flag & os.ST_RDONLY

        deadline = time.monotonic() + 15
        while not retired(pool.member, key):
            assert time.monotonic() < deadline, 'unlinked payload was not retired before export'
            time.sleep(.05)
        pool.ctl('filesystem', 'unmount', pool.name + '/child')
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('reopen', '--read-only')
        if mode == 'disjoint' or attached:
            if not mounted(child):
                pool.ctl('filesystem', 'mount', pool.name + '/child', str(child), '--read-only')
            assert mounted(child)
            assert os.statvfs(child).f_flag & os.ST_RDONLY
        assert not dead.exists()
        assert target.read_bytes() == UPDATE
        if attached:
            assert (child / 'anchor').read_bytes() == ATTACHED_BYTES
        if mode == 'disjoint' or attached:
            pool.ctl('filesystem', 'unmount', pool.name + '/child')
        pool.export()
        print(f'{mode}: sync {"completed" if completed else "waited"}; exact payload retirement and reopen', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=('disjoint', 'stale', 'attached', 'attached-replace'))
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument('--require-overlap', action='store_true')
    group.add_argument('--expect-wait', action='store_true')
    args = parser.parse_args()
    if args.mode == 'attached-replace' and not args.require_overlap:
        parser.error('attached-replace requires --require-overlap')
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode, args.require_overlap)
