#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise same-name volume snapshot recreation on the installed local Pool."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('--expect-name-reuse', action='store_true', help='negative control on the old package')
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
original = b'S' * 4096
modified = b'W' * 4096


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p


def wait_until(predicate, proc, log):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        assert proc.poll() is None, log.read_text()
        found = predicate()
        if found:
            return found
        time.sleep(.025)
    raise AssertionError(log.read_text())


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=20)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=10)
            raise


def history(root, member):
    pool = 'qasnap' + secrets.token_hex(4)
    mnt = root / 'mount'
    mnt.mkdir()
    source, renamed = f'{pool}/source', f'{pool}/renamed'
    snapshot = f'{source}@saved'
    members = ('--devices', member)
    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *members)
    source_id = json.loads(ctl('volume', 'create', source, '--size', '8M', '--json', *members).stdout)['id']

    @contextmanager
    def imported(phase):
        log = root / (phase + '.owner.log')
        with log.open('wb') as out:
            proc = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mnt,
                             *members], env=env, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        try:
            wait_until(lambda: os.path.ismount(mnt), proc, log)
            yield
            ctl('pool', 'export', pool)
            assert proc.wait(timeout=20) == 0 and not os.path.ismount(mnt), log.read_text()
        finally:
            stop(proc)
            if os.path.ismount(mnt):
                sp.run(['umount', mnt], check=True, timeout=10)

    @contextmanager
    def attach(target):
        log = root / 'attach.log'
        with log.open('wb') as out:
            proc = sp.Popen([cli, 'volume', 'attach', target, '--queue-depth', '8'], env=env,
                            stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)

        def find_disk():
            p = sp.run([cli, 'pool', 'status', pool, '--json'], env=env, text=True,
                       capture_output=True, timeout=10)
            if p.returncode != 0:
                return None
            for attachment in json.loads(p.stdout).get('block_attachments', []):
                if attachment['volume'] == target.split('/', 1)[1] and attachment.get('device'):
                    disk = Path(attachment['device'])
                    if disk.is_block_device():
                        return disk
            return None

        try:
            disk = wait_until(find_disk, proc, log)
            yield disk
            ctl('volume', 'detach', target)
            assert proc.wait(timeout=20) == 0, log.read_text()
            assert not disk.exists(), disk
        finally:
            stop(proc)

    def write(disk, data):
        with disk.open('r+b', buffering=0) as f:
            assert f.write(data) == len(data)
            os.fsync(f.fileno())

    def read(disk):
        with disk.open('rb', buffering=0) as f:
            return f.read(8192)

    def check(data, disk):
        assert read(disk) == data + bytes(4096), disk

    def describe(target):
        report = json.loads(ctl('snapshot', 'get', target, 'all', '--json').stdout)
        assert report['ok'], report
        return {row['property']: row['value'] for row in report['items']}

    def list_snapshots():
        return ctl('snapshot', 'list', pool).stdout

    def cut(target):
        ctl('snapshot', 'create', target)
        return describe(target)

    with imported('first'):
        with attach(source) as disk:
            write(disk, original)
        first = cut(snapshot)
        assert 'source@saved' in list_snapshots()
        ctl('snapshot', 'destroy', snapshot)
        assert 'source@saved' not in list_snapshots()
        ctl('snapshot', 'get', snapshot, 'identity.guid', '--json', expected=1)
        with attach(source) as disk:
            write(disk, modified)
        second = cut(snapshot)
        assert second['state.generation'] > first['state.generation']
        ctl('volume', 'rename', source, renamed)
        after_rename = dict(second)
        after_rename['snapshot.source'] = renamed
        assert describe(renamed + '@saved') == after_rename
        assert 'source@saved' not in list_snapshots()
        with attach(renamed) as disk:
            write(disk, original)

    with imported('reopened'):
        assert describe(renamed + '@saved') == after_rename
        ctl('snapshot', 'rollback', renamed + '@saved')
        assert describe(renamed + '@saved') == after_rename
        with attach(renamed) as disk:
            check(modified, disk)
        ctl('snapshot', 'destroy', renamed + '@saved')
        ctl('volume', 'rename', renamed, source)
        third = cut(snapshot)
        assert third['state.generation'] > second['state.generation']
        ctl('snapshot', 'destroy', snapshot)
        assert 'source@saved' not in list_snapshots()

    ids = first['identity.guid'], second['identity.guid'], third['identity.guid']
    assert all(receipt['snapshot.source_guid'] == source_id for receipt in (first, second, third))
    print('SNAPSHOT-IDS', *ids, flush=True)
    assert source_id not in ids, ids
    assert len(set(ids)) == (1 if args.expect_name_reuse else 3), ids
    print('REPRODUCED-SNAPSHOT-ID-REUSE' if args.expect_name_reuse else 'FRESH-SNAPSHOT-IDS-PASS', flush=True)


with tempfile.TemporaryDirectory(prefix='tidefs-volume-snapshot-id-') as scratch:
    root = Path(scratch)
    with (root / 'member').open('xb') as f:
        f.truncate(128 << 20)
    history(root, root / 'member')
