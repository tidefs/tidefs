#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check which mountpoint a completed local FUSE export reports."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import tempfile

from cache_lifecycle import scan, unmount

WITNESS = b'same Pool after a checked export\n'


def mounted(path):
    result = sp.run(['findmnt', '-rn', '-M', path, '-o', 'TARGET'],
                    text=True, capture_output=True, timeout=5)
    assert result.returncode in (0, 1) and not result.stderr, result
    return result.returncode == 0


def export(pool, *, machine):
    return sp.run([pool.cli, 'pool', 'export', pool.name, *(['--json'] if machine else [])],
                  env=pool.env, text=True, capture_output=True, timeout=60)


def run(cli, scratch, reference):
    scan.require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='export-mountpoint-', dir=scratch) as root:
        for phase in ('initial', 'replacement', 'detached'):
            pool = scan.Pool(cli, Path(root) / phase, b'e')
            moved = pool.row / 'replacement-path'
            moved.mkdir()
            child = pool.row / 'child'
            child.mkdir()
            cover = moved / 'foreign'
            covers_mounted = False
            try:
                with pool.member.open('xb') as f:
                    f.truncate(256 << 20)
                pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount',
                         '--devices', pool.member)
                pool.mount('initial')
                identity = pool.status()['pool_uuid']
                pid = pool.owner.pid
                (pool.mnt / 'witness').write_bytes(WITNESS)
                visible = str(pool.mnt)
                if phase == 'detached':
                    pool.ctl('fs', 'create', f'{pool.name}/child', '--no-mount')
                    pool.ctl('fs', 'mount', f'{pool.name}/child', child)
                    assert mounted(child)
                if phase != 'initial':
                    unmount(pool, pool.name)
                    visible = None
                if phase == 'replacement':
                    pool.ctl('fs', 'mount', pool.name, moved)
                    visible = str(moved)
                    assert (moved / 'witness').read_bytes() == WITNESS
                    cover.mkdir()
                    sp.run(['mount', '-t', 'tmpfs', '-o', 'size=1m', 'tmpfs', cover],
                           check=True, timeout=10)
                    covers_mounted = True
                    refusal = export(pool, machine=True)
                    assert refusal.returncode == 1, refusal
                    report = json.loads(refusal.stdout)
                    assert report['ok'] is False and 'shutdown_completed' not in report, report
                    assert f'unmanaged mount at {cover}' in report['error'], report
                    assert (moved / 'witness').read_bytes() == WITNESS
                    sp.run(['umount', '--no-canonicalize', cover], check=True, timeout=10)
                    covers_mounted = False
                if phase == 'detached':
                    assert mounted(child)
                status = pool.status()
                assert (status['pid'], status['pool_uuid'], status['mountpoint']) == (
                    pid, identity, visible), status
                machine = phase != 'replacement'
                result = export(pool, machine=machine)
                assert result.returncode == 0, result
                if machine:
                    receipt = json.loads(result.stdout)
                    assert receipt['shutdown_completed'] is True and receipt['state'] == 'Exported', receipt
                    assert (receipt['pid'], receipt['pool_uuid']) == (pid, identity), receipt
                    reported = receipt['mountpoint']
                else:
                    assert f'(pid {pid})' in result.stdout, result
                    assert 'live owner shutdown and Pool export completed' in result.stdout, result
                    prefix = '  mountpoint: '
                    [reported] = [line[len(prefix):] for line in result.stdout.splitlines()
                                  if line.startswith(prefix)]
                assert pool.owner.wait(timeout=45) == 0
                pool.owner = None
                assert not any(mounted(path) for path in (pool.mnt, moved, child))
                print(f'{phase}: export reported {reported!r} (observed {visible!r})', flush=True)
                assert reported == ('' if reference else (visible or '')), result
                pool.mount('reopen', '--read-only')
                assert pool.status()['pool_uuid'] == identity
                assert (pool.mnt / 'witness').read_bytes() == WITNESS
                pool.export()
            finally:
                if covers_mounted:
                    sp.run(['umount', '--lazy', '--no-canonicalize', cover], check=True, timeout=10)
                for path in (moved, child):
                    if mounted(path):
                        sp.run(['umount', '--lazy', '--no-canonicalize', path], check=True, timeout=10)
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', action='store_true', help='require the old empty mountpoint')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    run(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.reference)
