#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import json
import os
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description='Check installed local dataset incarnation identity.')
parser.add_argument('binary', type=Path)
parser.add_argument('--expect-name-reuse', action='store_true', help='negative control on the old package')
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, p
    return p


def mounted(path):
    return sp.run(['findmnt', '-rn', '-M', path], stdout=sp.DEVNULL, timeout=8).returncode == 0


def history(root):
    pool = 'qaid' + secrets.token_hex(4)
    member = root / 'member'
    with member.open('xb') as f:
        f.truncate(128 << 20)
    members = ('--devices', member)
    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *members)
    root_mnt, child_mnt = root / 'root', root / 'child'
    root_mnt.mkdir()
    child_mnt.mkdir()
    target = lambda name: f'{pool}/{name}'
    fs_create = ('filesystem', 'create', target('data'), '--json', '--no-mount')
    vol_create = ('volume', 'create', target('disk'), '--json', '--size', '8M')
    create = lambda *cmd: json.loads(ctl(*cmd).stdout)['id']
    first = (create(*fs_create, *members), create(*vol_create, *members))
    log = root / 'owner.log'

    def start():
        with log.open('wb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                              root_mnt, *members], env=env, stdout=out, stderr=sp.STDOUT)
        until = time.monotonic() + 15
        while time.monotonic() < until and owner.poll() is None:
            if mounted(root_mnt):
                return owner
            time.sleep(.025)
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=15)
        raise AssertionError(log.read_text())

    def destroy(kind, name, want):
        row = json.loads(ctl(kind, 'destroy', target(name), '--json').stdout)
        assert row['ok'] is True and row['name'] == name, row
        assert row.get('id', want if args.expect_name_reuse else None) == want, row

    owner = start()
    try:
        ctl('filesystem', 'mount', target('data'), child_mnt)
        with (child_mnt / 'guard').open('xb') as f:
            f.write(b'old incarnation')
            f.flush()
            os.fsync(f.fileno())
        with (child_mnt / 'guard').open('rb') as guard:
            ctl('filesystem', 'destroy', target('data'), '--force', expected=1)
            assert guard.read() == b'old incarnation'
        ctl('filesystem', 'umount', target('data'))
        ctl('filesystem', 'rename', target('data'), target('moved'))
        ctl('volume', 'rename', target('disk'), target('moved-disk'))
        ctl('filesystem', 'mount', target('moved'), child_mnt)
        assert (child_mnt / 'guard').read_bytes() == b'old incarnation'
        ctl('filesystem', 'umount', target('moved'))
        destroy('filesystem', 'moved', first[0])
        destroy('volume', 'moved-disk', first[1])
        second = (create(*fs_create), create(*vol_create))
        ctl('filesystem', 'mount', target('data'), child_mnt)
        assert not (child_mnt / 'guard').exists()
        ctl('filesystem', 'umount', target('data'))
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted(root_mnt)
        owner = start()
        destroy('filesystem', 'data', second[0])
        destroy('volume', 'disk', second[1])
        third = (create(*fs_create), create(*vol_create))
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted(root_mnt)
    finally:
        if owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        for path in (child_mnt, root_mnt):
            if mounted(path):
                sp.run(['umount', path], check=True, timeout=10)
    print('INCARNATIONS', first, second, third, flush=True)
    for seen in zip(first, second, third):
        assert len(set(seen)) == (1 if args.expect_name_reuse else 3), seen
    print('REPRODUCED-DATASET-ID-REUSE' if args.expect_name_reuse else 'FRESH-DATASET-IDS-PASS', flush=True)


with tempfile.TemporaryDirectory(prefix='tidefs-dataset-incarnation-') as scratch:
    history(Path(scratch))
