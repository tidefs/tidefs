#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check read-only Pool refusal and writable rename through a local FUSE owner."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess as sp
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, require_private_runtime


def inventory(pool):
    report = json.loads(pool.ctl('dataset', 'list', '--pool', pool.name, '--json'))
    return {row['name']: (row['type'], row['id']) for row in report['items']}


def member_digest(pool):
    with pool.member.open('rb') as member:
        return hashlib.file_digest(member, 'sha256').digest()


def check(pool, mount):
    path = lambda leaf: f'{pool.name}/{leaf}'
    witness = mount / 'witness'
    data = b'unchanged dataset payload'
    objects = [('filesystem', 'child'), ('volume', 'vol')]
    pool.mount('create')
    pool.ctl('filesystem', 'create', path('child'), '--no-mount')
    pool.ctl('volume', 'create', path('vol'), '--size', '1MiB')
    pool.ctl('filesystem', 'mount', path('child'), mount)
    witness.write_bytes(data)
    pool.ctl('filesystem', 'umount', path('child'))
    before = inventory(pool)
    pool.export()

    def root_policy(value):
        pool.ctl('filesystem', 'set', pool.name, f'access.readonly={value}', '--devices', pool.member)

    wrong = []
    for phase in ('explicit-read-only', 'root-read-only'):
        if phase == 'explicit-read-only':
            pool.mount(phase, '--read-only')
        else:
            root_policy('on')
            pool.mount(phase)
        opts = sp.check_output(['findmnt', '-rnf', '-M', pool.mnt, '-o', 'VFS-OPTIONS'],
                               text=True, timeout=5)
        assert 'ro' in opts.strip().split(','), opts
        assert inventory(pool) == before
        digest = member_digest(pool)
        for kind, leaf, message in [
            *((kind, leaf, f'{kind} rename: imported Pool is read-only') for kind, leaf in objects),
            ('filesystem', 'missing', "filesystem 'missing' does not exist"),
            ('volume', 'child', "'child' is a filesystem, not a volume"),
        ]:
            result = sp.run([pool.cli, kind, 'rename', path(leaf), path(leaf + '-new')],
                            env=pool.env, text=True, capture_output=True, timeout=30)
            assert result.returncode == 1 and not result.stdout, result
            print(f'{phase} {kind} {leaf}: {result.stderr.splitlines()[0]}', flush=True)
            if message not in result.stderr:
                wrong.append((phase, kind, leaf))
        assert inventory(pool) == before
        assert member_digest(pool) == digest, phase
        pool.export()

    root_policy('off')
    pool.mount('writable')
    after = before.copy()
    for kind, leaf in objects:
        dest = leaf + '-new'
        receipt = pool.ctl(kind, 'rename', path(leaf), path(dest))
        assert f"{kind} '{leaf}' renamed to '{dest}'" in receipt, receipt
        after[path(dest)] = after.pop(path(leaf))
    assert inventory(pool) == after
    pool.export()
    pool.mount('reopen', '--read-only')
    assert inventory(pool) == after
    pool.ctl('filesystem', 'mount', path('child-new'), mount, '--read-only')
    assert witness.read_bytes() == data
    pool.ctl('filesystem', 'umount', path('child-new'))
    pool.export()
    assert not wrong, f'wrong live rename refusal: {wrong}'


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='ro-rename-', dir=args.scratch.resolve(strict=True)) as work:
        work = Path(work)
        mount = work / 'child'
        mount.mkdir()
        pool = Pool(args.tidefsctl.resolve(strict=True), work / 'pool', b's')
        try:
            pool.seed()
            check(pool, mount)
        finally:
            pool.close()
