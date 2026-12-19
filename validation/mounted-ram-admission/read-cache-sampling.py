#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check read and GETATTR cache sample coverage through live Pool status."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from time import monotonic, sleep

from run import Pool, configure, mounted, require_private_runtime


def check(pool, phase, mounts, admission):
    status = pool.status()
    assert status['mounted_cache_host_admission'] == admission, status
    report = status['mounted_read_cache']
    sampling = dict(sampled_mounts=mounts, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True)
    assert report['sampling'] == sampling, report
    assert all(report[k] is not None for k in ('activity', 'residency', 'history')), report
    cache_only = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-only', '--json'))
    assert cache_only['mounted_read_cache'] == report, cache_only
    inode = status['mounted_inode_cache']
    assert inode['getattr_sampling'] == sampling, inode
    attrs = inode['getattr']
    assert attrs is not None, inode
    residency = {key: attrs[key] for key in ('entries', 'table_bytes')}
    assert inode['getattr_residency'] == residency, inode
    narrow = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-activity-only', '--json'))
    assert narrow['pool_uuid'] == status['pool_uuid'] and narrow['activity_only'] is True, narrow
    assert narrow['mounted_read_cache'] == {key: report[key] for key in
                                           ('import_id', 'sampling', 'activity', 'retired_activity')}, narrow
    getattr_counts = narrow['mounted_getattr_cache']
    assert getattr_counts == {'activity': attrs['activity'], 'sampling': sampling}, narrow
    assert not {'statfs', 'mounted_inode_cache'}.intersection(narrow), narrow
    for key in ('mounted_cache_host_admission', 'mounted_cache_host_bypass_reason'):
        assert narrow[key] == status[key], narrow
    text = pool.status(text=True)
    fields = ' '.join(f'{k}={str(v).lower()}' for k, v in sampling.items())
    assert f'cache sampling: {fields}\n' in text, text
    assert f'GETATTR sampling: {fields}\n' in text, text
    assert f'GETATTR residency: entries={residency["entries"]} table_bytes={residency["table_bytes"]}\n' in text, text
    attr_fields = ' '.join(f'{k}={v}' for k, v in (attrs['activity'] | {
        k: attrs[k] for k in ('entries', 'table_bytes')
    }).items())
    # JSON object iteration order is not the text format's order.
    [line] = [line for line in text.splitlines() if line.strip().startswith('GETATTR replies: ')]
    assert set(attr_fields.split()) == set(line.split()[2:]), (attrs, line)
    assert f'mounted cache host admission: {admission}\n' in text, text
    print(json.dumps(dict(phase=phase, sampling=sampling, getattr_sampling=getattr_counts['sampling'],
                          getattr_activity=attrs['activity'], getattr_entries=attrs['entries'],
                          getattr_table_bytes=attrs['table_bytes'], retained_bytes=report['retained_bytes'],
                          admission=admission, hits=report['activity']['hits'])), flush=True)
    return report, attrs


def detach_path(point):
    sp.run(['umount', '--lazy', '--no-canonicalize', point], check=True, timeout=15)
    assert not mounted(point), point


def retire_detached(pool, dataset):
    deadline = monotonic() + 10
    while True:
        reply = sp.run([pool.cli, 'fs', 'umount', dataset, '--json'], env=pool.env,
                       capture_output=True, text=True, timeout=15)
        result = json.loads(reply.stdout)
        if reply.returncode == 0:
            assert result['ok'] is True and result['operation'] == 'unmount', result
            # The root's public name is the Pool, even for an explicit /root request.
            expected = pool.name if dataset == pool.name + '/root' else dataset
            assert result['pool_name'] == pool.name and result['dataset'] == expected, result
            return
        assert reply.returncode == 1 and result['ok'] is False, reply
        assert (result['command'], result['operation'], result['kind'], result['retryable']) == (
            'filesystem', 'unmount', 'owner_busy', True), result
        assert monotonic() < deadline and pool.owner.poll() is None, reply
        sleep(.025)


def run(cli, scratch):
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='cache-sampling-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool, peer = Pool(cli, work / 'admitted', b'a'), Pool(cli, work / 'bypassed', b'b')
        stack.callback(pool.close)
        stack.callback(peer.close)
        pool.seed()
        peer.seed()
        pool.mount('seed-child', '--options', 'noatime')
        child = pool.name + '/child'
        count = json.loads(pool.ctl('dataset', 'create', 'filesystem', child, '--json'))
        child_mount = Path(count['mountpoint'])
        assert mounted(child_mount)
        child_file = child_mount / 'payload'
        with child_file.open('wb', buffering=0) as f:
            assert f.write(b'child') == 5
        pool.export()

        configure('one')
        pool.mount('admitted', '--options', 'noatime')
        if mounted(child_mount):
            pool.ctl('fs', 'umount', child)
        report, _ = check(pool, 'empty root', 1, 'reserved')
        assert report['retained_bytes'] == 0 and not report['datasets'], report
        with pool.file.open('rb', buffering=0) as f:
            assert f.read() == pool.payload
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
            assert os.pread(f.fileno(), len(pool.payload), 0) == pool.payload
            root_report, _ = check(pool, 'warm root', 1, 'reserved')
            assert root_report['activity']['hits'] == 1, root_report
            assert root_report['retained_bytes'] >= len(pool.payload), root_report

        pool.ctl('fs', 'mount', child, child_mount)
        assert mounted(child_mount)
        _, empty_child_attrs = check(pool, 'root and empty child', 2, 'reserved')
        with child_file.open('rb', buffering=0) as f:
            assert f.read() == b'child'
            warm, _ = check(pool, 'root and warm child', 2, 'reserved')
            assert len(warm['datasets']) == 2, warm
            # Path resolution can issue GETATTR during detach. Sample once
            # the path is gone, while this fd still pins the child carrier.
            detach_path(child_mount)
            draining, draining_attrs = check(pool, 'child path detached', 2, 'reserved')
            assert draining['activity'] == warm['activity'], (draining, warm)
            assert draining['retained_bytes'] == warm['retained_bytes'], (draining, warm)
            assert draining_attrs['activity']['fills'] > empty_child_attrs['activity']['fills'], draining_attrs
        retire_detached(pool, child)
        detached, detached_attrs = check(pool, 'child retired', 1, 'reserved')
        assert detached['activity'] == warm['activity'], (detached, warm)
        assert detached['retained_bytes'] == root_report['retained_bytes'], detached
        assert detached_attrs['activity'] == draining_attrs['activity'], (detached_attrs, draining_attrs)
        assert detached_attrs['table_bytes'] < draining_attrs['table_bytes'], (detached_attrs, draining_attrs)

        peer.mount('bypassed', '--options', 'noatime')
        assert peer.file.read_bytes() == peer.payload
        bypassed, _ = check(peer, 'other Pool bypasses', 1, 'bypassed')
        assert bypassed['retained_bytes'] == 0 and bypassed['limit_bytes'] == 0, bypassed
        unchanged, unchanged_attrs = check(pool, 'first Pool unchanged', 1, 'reserved')
        assert unchanged['activity'] == detached['activity'], unchanged
        assert unchanged_attrs == detached_attrs, (unchanged_attrs, detached_attrs)
        peer.export()
        with pool.file.open('rb', buffering=0):
            detach_path(pool.mnt)
            draining, draining_attrs = check(pool, 'root path detached', 1, 'reserved')
            assert draining['activity'] == detached['activity'], (draining, detached)
        retire_detached(pool, pool.name + '/root')
        unmounted, unmounted_attrs = check(pool, 'owner without mounts', 0, 'reserved')
        assert unmounted['retained_bytes'] == 0 and unmounted['activity'] == detached['activity'], unmounted
        assert unmounted_attrs['activity'] == draining_attrs['activity'], (unmounted_attrs, draining_attrs)
        assert unmounted_attrs['entries'] == unmounted_attrs['table_bytes'] == 0, unmounted_attrs
        pool.export()
        pool.mount('fresh', '--read-only')
        if mounted(child_mount):
            pool.ctl('fs', 'umount', child)
        fresh, fresh_attrs = check(pool, 'fresh import', 1, 'reserved')
        assert fresh['retained_bytes'] == 0 and fresh['activity']['hits'] == 0, fresh
        # Mount setup can miss and fill before the first status query.
        assert unmounted_attrs['activity']['hits'] > fresh_attrs['activity']['hits'] == 0, fresh_attrs
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True))
