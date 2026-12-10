#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise same-name volume clone recreation on the installed local Pool."""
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
    pool = 'qaclone' + secrets.token_hex(4)
    mnt = root / 'mount'
    mnt.mkdir()
    source, clone = f'{pool}/source', f'{pool}/clone'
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

    def create():
        ctl('snapshot', 'clone', 'create', clone, snapshot)

    def destroy():
        report = json.loads(ctl('volume', 'destroy', clone, '--json').stdout)
        assert report['ok'] and report['name'] == 'clone', report
        return report['id']

    with imported('first'):
        with attach(source) as disk:
            write(disk, original)
        ctl('snapshot', 'create', snapshot)
        create()
        with attach(clone) as disk:
            check(original, disk)
            write(disk, modified)
            check(modified, disk)
        first = destroy()
        create()
        with attach(clone) as disk:
            check(original, disk)
    with imported('reopened'):
        with attach(clone) as disk:
            check(original, disk)
        second = destroy()
        create()
        with attach(clone) as disk:
            check(original, disk)
        third = destroy()
        with attach(source) as disk:
            check(original, disk)
        ctl('snapshot', 'destroy', snapshot)
    ids = first, second, third
    print('CLONE-IDS', *ids, flush=True)
    assert source_id not in ids, ids
    assert len(set(ids)) == (1 if args.expect_name_reuse else 3), ids
    print('REPRODUCED-CLONE-ID-REUSE' if args.expect_name_reuse else 'FRESH-CLONE-IDS-PASS', flush=True)


with tempfile.TemporaryDirectory(prefix='tidefs-volume-clone-') as scratch:
    root = Path(scratch)
    with (root / 'member').open('xb') as f:
        f.truncate(128 << 20)
    history(root, root / 'member')
