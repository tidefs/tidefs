#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check warm owner caches and an existing shared mapping across rollback."""

import argparse
from contextlib import ExitStack
import json
import mmap
import os
from pathlib import Path
import tempfile
from uuid import UUID

from cache_lifecycle import ROOT, WIDTH, read_from, status
from mapped_read_advice import PAGE, reads
from warm_timing import capture, scan, tracer


def write(path, body, mode):
    with path.open(mode, buffering=0) as writer:
        assert writer.write(body) == len(body)
        os.fsync(writer.fileno())


def view(pool):
    report = status(pool)
    cache = report['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=2, unavailable_mounts=0, busy_mounts=0,
                                    retired_activity_complete=True), cache
    rows = {r['dataset_id']: r for r in cache['datasets']}
    return (report['pool_uuid'], cache['import_id']), cache, rows


def load_page(mapping, trace, expected):
    offset = 3 * PAGE
    with capture(trace):
        actual = mapping[offset:offset + PAGE]
    assert actual == expected[offset:offset + PAGE], (actual[:16].hex(), expected[offset:offset + 16].hex())
    return reads((trace / 'trace').read_text())


def run(cli, scratch, scope, refresh_before_rollback=False):
    scan.require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    scan.configure('one')
    saved, replaced, neighbor = (scan.data(i)[:WIDTH] for i in (27, 28, 29))
    with tempfile.TemporaryDirectory(prefix='mapped-rollback-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.mount('seed-snapshot', '--options', 'noatime')
            child = pool.mnt / 'child'
            source = pool.name + '/child'
            created = json.loads(pool.ctl('dataset', 'create', 'filesystem', source, '--json'))
            assert created['mountpoint'] == str(child), created
            child_id = UUID(created['id']).hex
            if scope == 'root':
                target, witness = pool.mnt / 'victim', child / 'witness'
                target_id, witness_id, source = ROOT, child_id, pool.name
            else:
                target, witness = child / 'victim', pool.mnt / 'witness'
                target_id, witness_id = child_id, ROOT
            write(target, saved, 'xb')
            write(witness, neighbor, 'xb')
            snapshot = source + '@before'
            pool.ctl('snapshot', 'create', snapshot)
            write(target, replaced, 'r+b')
            pool.export()

            pool.mount('rollback', '--options', 'noatime')
            with ExitStack() as stack:
                target_fd = stack.enter_context(target.open('rb', buffering=0)).fileno()
                witness_fd = stack.enter_context(witness.open('rb', buffering=0)).fileno()
                for fd, body in ((target_fd, replaced), (witness_fd, neighbor)):
                    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                    read_from(fd, body)
                    read_from(fd, body)
                mapping = stack.enter_context(mmap.mmap(target_fd, WIDTH, flags=mmap.MAP_SHARED,
                                                        prot=mmap.PROT_READ))
                if refresh_before_rollback:
                    _, _, prior = view(pool)
                    offset = 3 * PAGE + 19
                    payload = b'rollback marker'
                    with target.open('r+b', buffering=0) as writer:
                        assert os.pwrite(writer.fileno(), payload, offset) == len(payload)
                        os.fsync(writer.fileno())
                        _, _, written = view(pool)
                        before = prior[target_id]
                        after = written[target_id]
                        assert after['retained_bytes'] == before['retained_bytes']
                        assert after['mount_activity']['file_refreshes'] == before['mount_activity']['file_refreshes'] + 1
                        assert written[witness_id] == prior[witness_id]
                        replaced = replaced[:offset] + payload + replaced[offset+len(payload):]
                        read_from(target_fd, replaced)
                trace = stack.enter_context(tracer(False))
                inode = os.fstat(target_fd).st_ino
                assert mapping[:] == replaced
                assert not load_page(mapping, trace, replaced), 'expected a kernel page hit before rollback'
                identity, before, warm = view(pool)
                assert set(warm) == {target_id, witness_id}, warm
                for row in warm.values():
                    assert row['mount_residency']['whole_file_bytes'] == WIDTH, row
                    assert row['mount_activity']['hits'] >= 1, row
                print(json.dumps(dict(scope=scope, phase='warm', retained_bytes=before['retained_bytes'])), flush=True)

                assert "rolled back to snapshot 'before'" in pool.ctl('snapshot', 'rollback', snapshot)
                # Only status before the first mapped load: no advice to drop
                # pages, unmapping, new file open, or target read to warm it.
                current, after, rows = view(pool)
                assert current == identity, (identity, current)
                assert set(rows) == {witness_id}, rows
                assert rows[witness_id] == warm[witness_id], rows
                assert before['retained_bytes'] - after['retained_bytes'] == warm[target_id]['retained_bytes']
                assert after['activity']['invalidations'] > before['activity']['invalidations'], after
                refault = load_page(mapping, trace, saved)
                assert refault, 'expected a FUSE refault after rollback'
                assert not load_page(mapping, trace, saved), 'expected the refault to warm the kernel page'
                assert mapping[:] == saved
                assert os.fstat(target_fd).st_ino == target.stat().st_ino == inode

                read_from(witness_fd, neighbor)
                _, _, final = view(pool)
                prior = warm[witness_id]['mount_activity']
                assert final[witness_id]['mount_activity']['hits'] == prior['hits'] + 1, final
                assert final[witness_id]['mount_activity']['fills'] == prior['fills'], final
                print(json.dumps(dict(scope=scope, phase='restored', mapping_read_sizes=dict(refault),
                                      released_bytes=warm[target_id]['retained_bytes'], sibling_hits=1)), flush=True)
            pool.export()
            pool.mount('reimport', '--read-only')
            assert target.read_bytes() == saved and witness.read_bytes() == neighbor
            pool.export()
            print(json.dumps(dict(scope=scope, reimport_files=2)), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('scope', choices=('root', 'child'))
    parser.add_argument('--refresh-before-rollback', action='store_true')
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.scope, args.refresh_before_rollback)
