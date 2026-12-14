#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold an idle reclaim manifest read while a mounted dataset syncs."""

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import ExitStack
import json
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


def busy_offsets(member, anchor, discarded):
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        witness = media.find(ATTACHED_PREFIX)
        assert media[witness - 84:witness - 52] == anchor
        choices = []
        at = media.find(b'VLFSPLAN')
        while at >= 96:
            header = at - 96
            if media[header:header + 8] == b'VLOSREC1':
                birth = int.from_bytes(media[header + 16:header + 24], 'little')
                length = int.from_bytes(media[header + 24:header + 32], 'little')
                keys = [media[row + 4:row + 36] for row in range(at + 36, at + length, 44)]
                if anchor in keys:
                    choices.append((birth, at, discarded in keys))
            at = media.find(b'VLFSPLAN', at + 8)
        _, manifest, contains_dead = max(choices)
        assert not contains_dead
        return manifest, witness - 140


def final_snapshot_row_offset(member, anchor, discarded):
    # The fixture has one snapshot and a small inline child manifest. Only
    # its current root (not the older snapshot root) has the final catalog row.
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        def number(at):
            return int.from_bytes(media[at:at + 8], 'little')

        records = {}
        manifests = []
        at = media.find(b'VLOSREC1')
        while at >= 0:
            if media[at + 10:at + 14] == b'\x01\0\x60\0':
                key = media[at + 56:at + 88]
                records[key] = max((number(at + 16), at), records.get(key, (0, 0)))
                start = at + 96
                if media[start:start + 8] == b'VLFSPLAN':
                    end = start + number(at + 24)
                    rows = range(start + 36, end, 44)
                    keys = [media[row + 4:row + 36] for row in rows]
                    if anchor in keys and discarded not in keys and media[rows[-1]:rows[-1] + 2] == b'\x06\0':
                        manifests.append((number(at + 16), keys[-1]))
            at = media.find(b'VLOSREC1', at + 8)
        _, key = max(manifests)
        _, location = records[key]
        start = location + 96
        assert b'VFSSNP21' in media[start:start + number(location + 24)]
        return location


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
    busy = mode in ('busy-envelope', 'busy-stale')
    stale = mode == 'busy-stale'
    attached = mode in ('attached', 'attached-replace') or busy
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
        if busy:
            owner_arm, owner_ready, owner_release, trace = (
                work / name for name in ('owner-arm', 'owner-ready', 'owner-release', 'manifest-reads'))
            os.mkfifo(owner_release, 0o600)
            owner_gate = os.open(owner_release, os.O_RDWR | os.O_NONBLOCK)
            cleanup.callback(os.close, owner_gate)
            pool.env.update(TIDEFS_TEST_SYNC_ARM=str(owner_arm), TIDEFS_TEST_SYNC_READY=str(owner_ready),
                            TIDEFS_TEST_SYNC_RELEASE=str(owner_release), TIDEFS_TEST_IDLE_ENVELOPE_READS=str(trace))
            offsets, visit = work / 'offsets', work / 'first-anchor-check'
            pool.env.update(TIDEFS_TEST_IDLE_ENVELOPE_OFFSETS=str(offsets),
                            TIDEFS_TEST_IDLE_ENVELOPE_VISIT=str(visit))
            if stale:
                pool.env['TIDEFS_TEST_IDLE_READY_WRITER'] = str(ready)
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
        if not busy:
            arm.touch(exist_ok=False)
        dead.unlink()
        directory = os.open(reclaim_dir, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        if busy:
            child_name = pool.name + '/child'
            pool.ctl('filesystem', 'unmount', child_name)
            assert not mounted(child) and not retired(pool.member, key)
            offsets.write_text('%d %d\n' % busy_offsets(pool.member, manifest_key.read_bytes(), key))
            arm.touch(exist_ok=False)
            pool.ctl('filesystem', 'mount', child_name, str(child))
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
            if busy:
                assert trace.read_bytes() == b'r'
                owner_arm.touch(exist_ok=False)
                if stale:
                    operation = threads.submit(sync_target)
                else:
                    operation = threads.submit(pool.ctl, 'pool', 'scrub', pool.name, '--json')
                try:
                    wait_for(owner_ready, pool.owner)
                    assert os.write(gate, b'g') == 1
                    # Observe the daemon main thread back in its timed wait
                    # while the other operation still holds the owner.
                    wchan = Path(f'/proc/{pool.owner.pid}/wchan')
                    deadline = time.monotonic() + 5
                    while 'futex' not in wchan.read_text():
                        assert time.monotonic() < deadline, 'scheduler did not leave the held member read'
                        time.sleep(.001)
                    assert not operation.done() and not retired(pool.member, key)
                finally:
                    assert os.write(owner_gate, b'g') == 1
                result = operation.result(timeout=15)
                if not stale:
                    report = json.loads(result)
                    assert report['state_source'] == 'live-owner' and report['pass'] and report['blocks_clean'] > 0
            else:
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
        if busy:
            assert visit.exists(), 'strict anchor check did not run'
            reads = len(trace.read_bytes())
            assert (reads == 1 if overlap and not stale else reads > 1), ('exact envelope reads', reads)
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
        assert target.read_bytes() == (b'old' if busy and not stale else UPDATE)
        if attached:
            assert (child / 'anchor').read_bytes() == ATTACHED_BYTES
        if mode == 'disjoint' or attached:
            pool.ctl('filesystem', 'unmount', pool.name + '/child')
        pool.export()
        if busy:
            print(f'{mode}: {reads} exact manifest read(s); exact payload retirement and reopen', flush=True)
        else:
            print(f'{mode}: sync {"completed" if completed else "waited"}; exact payload retirement and reopen', flush=True)


def ready_handoff(cli, scratch, first):
    require_private_runtime()
    configure('one')
    work = Path(tempfile.mkdtemp(prefix='idle-reclaim-ready-', dir=scratch))
    print('fixture:', work, flush=True)
    pool = Pool(cli, work / 'pool', b'g')
    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        pool.seed()
        arm, held, release, selector_arm, selector, select_release, offset = (
            work / name for name in ('arm', 'held-edge', 'release-edge', 'allow-selector-hold',
                                     'held-selector', 'release-selector', 'edge-offset'))
        for path in (release, select_release):
            os.mkfifo(path, 0o600)
        edge_gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        selector_gate = os.open(select_release, os.O_RDWR | os.O_NONBLOCK)
        cleanup.callback(os.close, edge_gate)
        cleanup.callback(os.close, selector_gate)
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                        TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(held),
                        TIDEFS_TEST_STALL_RELEASE=str(release), TIDEFS_TEST_STALL_EXACT_READ_OFFSET=str(offset),
                        TIDEFS_TEST_IDLE_READY_WRITER=str(held), TIDEFS_TEST_SYNC_ARM=str(selector_arm),
                        TIDEFS_TEST_SYNC_READY=str(selector), TIDEFS_TEST_SYNC_RELEASE=str(select_release))
        pool.mount('held-final-walk', '--options', 'noatime')
        child = pool.mnt / 'child'
        child_name = pool.name + '/child'
        pool.ctl('dataset', 'create', 'filesystem', child_name)
        assert mounted(child)
        cleanup.callback(lambda: sp.run(['umount', '-l', child], check=True, timeout=10) if mounted(child) else None)
        anchor, dead, writer = child / 'anchor', child / 'dead', pool.mnt / 'writer'
        def seed(path, data):
            with path.open('xb', buffering=0) as file:
                assert file.write(data) == len(data)
                os.fsync(file.fileno())

        seed(anchor, ATTACHED_BYTES)
        snapshot = child_name + '@anchor'
        pool.ctl('snapshot', 'create', snapshot)
        seed(dead, PAYLOAD)
        seed(writer, b'old')
        key = chunk_key(pool.member, WITNESS)
        with writer.open('r+b', buffering=0) as file, ThreadPoolExecutor(max_workers=1) as threads:
            dead.unlink()
            directory = os.open(child, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
            # A fresh child has no cached evidence for the live anchor. Close
            # leaves its ordinary idle debt pending on this carrier.
            pool.ctl('filesystem', 'unmount', child_name)
            assert not mounted(child) and not retired(pool.member, key)
            offset.write_text(str(final_snapshot_row_offset(pool.member, chunk_key(pool.member, ATTACHED_PREFIX), key)))
            arm.touch(exist_ok=False)
            pool.ctl('filesystem', 'mount', child_name, str(child))
            wait_for(held, pool.owner)
            assert not retired(pool.member, key)
            selector_arm.touch(exist_ok=False)

            def sync():
                assert os.pwrite(file.fileno(), UPDATE, 0) == len(UPDATE)
                os.fsync(file.fileno())

            write = threads.submit(sync)
            try:
                time.sleep(.2)
                assert not write.done(), 'foreground did not wait for the guarded edge'
            finally:
                assert os.write(edge_gate, b'g') == 1
            try:
                wait_for(selector, pool.owner)
                saw_first = retired(pool.member, key)
                assert saw_first == first, ('retired before writer selection', saw_first, first)
            finally:
                assert os.write(selector_gate, b'g') == 1
            write.result(timeout=15)

        deadline = time.monotonic() + 15
        while not retired(pool.member, key):
            assert time.monotonic() < deadline, 'unlinked payload was not retired before export'
            time.sleep(.05)
        pool.ctl('filesystem', 'unmount', child_name)
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('reopen', '--read-only')
        if not mounted(child):
            pool.ctl('filesystem', 'mount', child_name, str(child), '--read-only')
        assert mounted(child) and os.statvfs(child).f_flag & os.ST_RDONLY
        assert not dead.exists()
        assert anchor.read_bytes() == ATTACHED_BYTES and writer.read_bytes() == UPDATE
        pool.ctl('snapshot', 'scrub', snapshot)
        pool.ctl('filesystem', 'unmount', child_name)
        pool.export()
        print(f'ready: exact retirement {"before" if first else "after"} the writer selector; exact reopen', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=('disjoint', 'stale', 'attached', 'attached-replace', 'ready', 'busy-envelope', 'busy-stale'))
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument('--require-overlap', action='store_true')
    group.add_argument('--expect-wait', action='store_true')
    args = parser.parse_args()
    if args.mode == 'attached-replace' and not args.require_overlap:
        parser.error('attached-replace requires --require-overlap')
    cli, scratch = args.cli.resolve(strict=True), args.scratch.resolve(strict=True)
    if args.mode == 'ready':
        ready_handoff(cli, scratch, args.require_overlap)
    else:
        main(cli, scratch, args.mode, args.require_overlap)
