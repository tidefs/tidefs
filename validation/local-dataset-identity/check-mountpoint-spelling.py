#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check that equivalent mountpoint spellings take the same FUSE preflight."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import sys
import tempfile
from contextlib import contextmanager

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, require_private_runtime


@contextmanager
def temporary_mount(args, path):
    sp.run(['mount', *args, path], check=True, timeout=10)
    try:
        yield
    finally:
        sp.run(['umount', '--no-canonicalize', path], check=True, timeout=10)


def mount_row(path):
    return sp.check_output(['findmnt', '-rnf', '-M', path, '-o', 'TARGET,FSTYPE,ID'],
                           text=True, timeout=5)


def check(pool, work):
    name = f'{pool.name}/child'
    created = json.loads(pool.ctl('filesystem', 'create', name, '--no-mount', '--json'))
    uuid = pool.status()['pool_uuid'].replace('-', '')
    point = work / 'occupied mount'
    point.mkdir()
    alias = work / 'alias'
    alias.symlink_to(point)
    wrong = []
    with temporary_mount(['-t', 'tmpfs', '-o', 'size=1m', 'tmpfs'], point):
        previous = mount_row(point)
        assert ' tmpfs ' in previous
        # All existing FUSE sessions retain their open device. Only a new
        # startup in this private namespace would see the substituted device.
        with temporary_mount(['--bind', '/dev/null'], '/dev/fuse'):
            for path, reason in (
                (str(point), 'mount path is already mounted'),
                (str(point) + '/', 'mount path is already mounted'),
                ('/' + str(point), 'mount path is already mounted'),
                (str(alias), 'mount path is not a plain directory'),
            ):
                result = sp.run([pool.cli, 'filesystem', 'mount', name, path, '--json'],
                                env=pool.env, text=True, capture_output=True, timeout=30)
                report = json.loads(result.stdout)
                assert result.returncode == 1 and not result.stderr, result
                assert report['ok'] is False and report['pool_uuid'] == uuid, report
                assert mount_row(point) == previous, (previous, mount_row(point))
                print(f'{path!r}: {report["error"]}', flush=True)
                if reason not in report['error']:
                    wrong.append(path)
            payload = point / 'kept'
            payload.write_bytes(b'host data')
            assert payload.read_bytes() == b'host data'
    mounted = json.loads(pool.ctl('filesystem', 'mount', name, str(point) + '/', '--json'))
    assert mounted['mountpoint'] == str(point), mounted
    rows = json.loads(pool.ctl('dataset', 'list', '--pool', pool.name, '--json'))['items']
    row, = (row for row in rows if row['name'] == name)
    assert row['id'] == created['id'] and row['mountpoint'] == str(point), row
    pool.ctl('filesystem', 'umount', name)
    pool.export()
    assert not wrong, f'occupied spellings reached a later check: {wrong}'


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='mount-spelling-', dir=args.scratch.resolve(strict=True)) as work:
        work = Path(work)
        pool = Pool(args.tidefsctl.resolve(strict=True), work / 'pool', b's')
        try:
            pool.seed()
            pool.mount('live')
            check(pool, work)
        finally:
            pool.close()
