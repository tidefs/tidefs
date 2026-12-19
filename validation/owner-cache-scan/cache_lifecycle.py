#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check Pool-lifetime cache totals across writable FUSE mount changes."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from time import monotonic, sleep
from uuid import UUID

from warm_timing import scan


ROOT = '0' * 32
FIELDS = ('hits', 'misses', 'fills', 'hit_bytes')
WIDTH = 64 << 10
ACTIVITY_FIELDS = ('import_id', 'sampling', 'activity', 'retired_activity')


def status(pool, *, unavailable=False, activity_only=False):
    mode = '--cache-activity-only' if activity_only else '--cache-only'
    args = [pool.cli, 'pool', 'status', pool.name, mode, '--json']
    deadline = monotonic() + 8
    while True:
        result = sp.run(args, env=pool.env, text=True, capture_output=True, timeout=5)
        value = json.loads(result.stdout)
        if unavailable:
            assert result.returncode == 1 and value['ok'] is False, value
            assert value['owner_required'] is True and value['pool_name'] == pool.name, value
            assert {'mounted_read_cache', 'mounted_getattr_cache'}.isdisjoint(value), value
            return
        if result.returncode == 0:
            assert value['cache_only'] is True and value['source_classification'] == 'source:live-owner', value
            assert value['pool_name'] == pool.name, value
            assert not {'statfs', 'mounted_inode_cache'}.intersection(value), value
            if activity_only:
                assert value['activity_only'] is True, value
                assert ('mounted_cache_host_admission' in value) == ('mounted_cache_host_bypass_reason' in value), value
                assert set(value['mounted_read_cache']) in (set(ACTIVITY_FIELDS), set(ACTIVITY_FIELDS[:-1])), value
            return value
        assert value.get('kind') == 'owner_busy' and value.get('retryable') is True, value
        assert monotonic() < deadline and pool.owner.poll() is None, (value, result.stderr)
        sleep(.025)


def activity(hits, fills):
    return hits, fills, fills, hits * WIDTH


def counts(activity):
    return tuple(activity[key] for key in FIELDS)


def view(pool, label, mounts, hits, fills, residents, identity=None, *, check_text=False, observer=None):
    narrow = status(pool)
    full = pool.status()
    assert narrow['pool_uuid'] == full['pool_uuid'], (narrow, full)
    assert narrow['mounted_cache_host_admission'] == full['mounted_cache_host_admission'] == 'reserved'
    data = narrow['mounted_read_cache']
    assert data == full['mounted_read_cache'], (data, full['mounted_read_cache'])
    counters = status(pool, activity_only=True)
    assert counters['pool_uuid'] == narrow['pool_uuid'], counters
    expected_cache = {key: data[key] for key in ACTIVITY_FIELDS}
    assert counters['mounted_read_cache'] == expected_cache, (label, counters)
    attrs = full['mounted_inode_cache']
    assert counters['mounted_getattr_cache'] == {
        'activity': attrs['getattr']['activity'], 'sampling': attrs['getattr_sampling'],
    }, counters
    assert 'mounted_getattr_cache' not in narrow, narrow
    import_id = data['import_id']
    assert isinstance(import_id, str) and len(import_id) == 32, data
    assert bytes.fromhex(import_id).hex() == import_id, data
    current = (narrow['pool_uuid'], import_id)
    if identity is not None:
        assert current == identity, (label, current, identity)
    total = activity(hits, fills)
    retired = tuple(value - sum(sample[i] for sample in residents.values())
                    for i, value in enumerate(total))
    assert counts(data['retired_activity']) == retired, (label, retired, data)
    if check_text:
        text = pool.status(text=True).splitlines()
        assert f'    import ID: {import_id}' in text
        line, = [line for line in text if line.startswith('    activity from closed mounts: ')]
        assert line.startswith(f'    activity from closed mounts: hits={retired[0]} '
                               f'misses={retired[1]} hit_bytes={retired[3]} fills={retired[2]} '), line
        discovery = json.loads(Path(full['socket_path']).with_name('owner.json').read_text())
        assert discovery['pool_uuid'] == current[0]
        assert discovery['cache_import_id'] == import_id
    assert data['buffered_manifest_bytes'] == 0, data
    assert data['sampling'] == dict(sampled_mounts=mounts, unavailable_mounts=0, busy_mounts=0,
                                    retired_activity_complete=True), data
    assert (data['limit_bytes'], data['dataset_limit_bytes']) == (32 << 20, 16 << 20), data
    assert counts(data['activity']) == total, data
    assert data['uncharged_activity'] == data['uncharged_history'] == [], data
    rows = {r['dataset_id']: r for r in data['datasets']}
    assert len(rows) == len(data['datasets']) and set(rows) == set(residents), data
    gauges = dict.fromkeys(data['residency'], 0)
    charge = 0
    for id_, expected in residents.items():
        row = rows[id_]
        assert counts(row['mount_activity']) == expected, row
        assert row['mount_history'] is not None, row
        now = row['mount_residency']
        assert (now['whole_files'], now['whole_file_bytes'], now['windows']) == (1, WIDTH, 0), row
        assert row['retained_bytes'] == WIDTH + now['table_bytes'], row
        for key in gauges:
            gauges[key] += now[key]
        charge += row['retained_bytes']
    assert data['residency'] == gauges and data['retained_bytes'] == charge, data
    if observer is not None:
        from cache_watch import read_row
        for _ in range(64):
            row, length = read_row(observer, pool, current)
            assert 'retired_activity' in row['mounted_read_cache'], row
            if row['mounted_read_cache'] == expected_cache:
                break
        else:
            raise AssertionError((label, expected_cache, row))
        extra = len(json.dumps({'retired_activity': expected_cache['retired_activity']},
                               separators=(',', ':'))) - 1
        print(json.dumps(dict(watch_phase=label, watch_bytes=length, extra_bytes=extra,
                              retired_hits=retired[0])), flush=True)
    print(json.dumps(dict(phase=label, pool_uuid=current[0], import_id=import_id, coverage=mounts,
                          hits=hits, fills=fills, retired_hits=retired[0], retired_fills=retired[2],
                          datasets=sorted(rows), retained_bytes=charge)), flush=True)
    return current


def read_from(fd, body):
    os.posix_fadvise(fd, 0, WIDTH, os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, WIDTH, 0) == body, fd


def read(file, body, repeats=0):
    with file.open('rb', buffering=0) as reader:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for _ in range(repeats + 1):
            read_from(fd, body)


def unmount(pool, target, *, expect_drain=False):
    command = [pool.cli, 'fs', 'umount', target]
    deadline = monotonic() + 10
    while True:
        result = sp.run(command, env=pool.env, text=True, capture_output=True, timeout=30)
        if result.returncode == 0:
            assert not expect_drain, result
            return
        assert result.returncode == 1, result
        draining = 'was detached but its carrier is still draining;' in result.stderr
        if draining and expect_drain:
            return
        busy = 'live Pool owner busy; retry filesystem unmount' in result.stderr
        assert (busy or draining) and monotonic() < deadline and pool.owner.poll() is None, result
        sleep(.025)


def detach_with_reader(pool, child, target, body, dataset, identity, observer):
    with (child / 'payload').open('rb', buffering=0) as reader:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        # Only the path is detached. Keep the existing FUSE reference open.
        sp.run(['umount', '--lazy', '--no-canonicalize', child], check=True, timeout=15)
        assert not (child / 'payload').exists(), child
        assert child.stat().st_dev == pool.mnt.stat().st_dev, child
        root = activity(1, 1)
        view(pool, 'child path detached', 2, 3, 2, {ROOT: root, dataset: activity(2, 1)}, identity, observer=observer)
        read_from(fd, body)
        unmount(pool, target, expect_drain=True)
        view(pool, 'child close refused', 2, 4, 2, {ROOT: root, dataset: activity(3, 1)}, identity, observer=observer)
        read_from(fd, body)
        view(pool, 'reader still served', 2, 5, 2, {ROOT: root, dataset: activity(4, 1)}, identity, observer=observer)


def run(cli, scratch, detached_drain, watch_cli):
    from cache_watch import watch

    scan.require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    scan.configure('two')
    with tempfile.TemporaryDirectory(prefix='cache-only-lifecycle-', dir=scratch) as root, ExitStack() as stack:
        pool = scan.Pool(cli, Path(root) / 'pool', b'p')
        peer = scan.Pool(cli, Path(root) / 'peer', b'q')
        for owner in (pool, peer):
            stack.callback(owner.close)
            owner.seed()
        child = pool.mnt / 'child'
        target = pool.name + '/child'
        child_body = scan.data(7)[:WIDTH]
        pool.mount('seed-child', '--options', 'noatime')
        created = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
        dataset = UUID(created['id']).hex
        assert dataset != ROOT and created['mountpoint'] == str(child), created
        with (child / 'payload').open('xb', buffering=0) as writer:
            assert writer.write(child_body) == WIDTH
            os.fsync(writer.fileno())
        pool.export()
        status(pool, unavailable=True)
        status(pool, unavailable=True, activity_only=True)

        pool.mount('lifetime', '--options', 'noatime')
        peer.mount('peer', '--options', 'noatime')
        observer = stack.enter_context(watch(pool, cli=watch_cli))
        identity = view(pool, 'initial', 2, 0, 0, {}, check_text=True, observer=observer)
        peer_identity = view(peer, 'peer initial', 1, 0, 0, {})
        assert peer_identity[0] != identity[0] and peer_identity[1] != identity[1]
        read(pool.file, pool.payload, repeats=1)
        read(child / 'payload', child_body, repeats=2)
        read(peer.file, peer.payload, repeats=3)
        primary, child_first = activity(1, 1), activity(2, 1)
        view(pool, 'both resident', 2, 3, 2, {ROOT: primary, dataset: child_first}, identity)
        peer_active = {ROOT: activity(3, 1)}
        view(peer, 'peer resident', 1, 3, 1, peer_active, peer_identity)

        extra_hits = 0
        if detached_drain:
            detach_with_reader(pool, child, target, child_body, dataset, identity, observer)
            extra_hits = 2
        unmount(pool, target)
        view(pool, 'child retired', 1, 3 + extra_hits, 2, {ROOT: primary}, identity, observer=observer)
        pool.ctl('fs', 'mount', target, child, '--read-only')
        view(pool, 'child reattached empty', 2, 3 + extra_hits, 2, {ROOT: primary}, identity)
        read(child / 'payload', child_body, repeats=1)
        view(pool, 'child refilled', 2, 4 + extra_hits, 3, {ROOT: primary, dataset: activity(1, 1)}, identity)
        unmount(pool, target)
        view(pool, 'child retired again', 1, 4 + extra_hits, 3, {ROOT: primary}, identity, observer=observer)
        view(peer, 'peer unchanged', 1, 3, 1, peer_active, peer_identity)

        unmount(pool, pool.name + '/root')
        view(pool, 'no live mounts', 0, 4 + extra_hits, 3, {}, identity, check_text=True, observer=observer)
        pool.export()
        status(pool, unavailable=True)
        status(pool, unavailable=True, activity_only=True)
        pool.mount('fresh', '--read-only')
        # The child has a recorded mountpoint and returns with the Pool.
        with watch(pool, cli=watch_cli) as fresh_observer:
            fresh = view(pool, 'fresh import', 2, 0, 0, {}, check_text=True, observer=fresh_observer)
        assert fresh[0] == identity[0] and fresh[1] not in (identity[1], peer_identity[1])
        for file, body in ((pool.file, pool.payload), (child / 'payload', child_body)):
            assert file.read_bytes() == body, file
        pool.export()
        peer.export()
        peer.mount('peer fresh', '--read-only')
        peer_fresh = view(peer, 'peer fresh import', 1, 0, 0, {})
        assert peer_fresh[0] == peer_identity[0]
        assert peer_fresh[1] not in (identity[1], peer_identity[1], fresh[1])
        assert peer.file.read_bytes() == peer.payload
        peer.export()
    print(json.dumps(dict(verified_files=3, retired_mounts=3, exported_refusals=2,
                          refused_drains=int(detached_drain))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--detached-drain', action='store_true',
                        help='hold a child reader open across external detach and refused close')
    parser.add_argument('--watch-cli', type=Path, help='use a different CLI for the persistent watch')
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.detached_drain, args.watch_cli)
