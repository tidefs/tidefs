#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the Linux mount source independently of the live Pool identity."""
import argparse
from pathlib import Path
import subprocess as sp
import tempfile

from cache_lifecycle import scan, unmount


def assert_source(path, expected, phase):
    report = sp.check_output(['findmnt', '-rn', '-M', path, '-o', 'SOURCE,FSTYPE'],
                             text=True, timeout=5).strip()
    print(f'{phase}: {report}', flush=True)
    assert report == f'{expected} fuse', (path, report, expected)


def run(cli, scratch, reference):
    scan.require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='root-source-', dir=scratch) as root:
        for name in (None, '/dev/tidefs-root-source-witness'):
            pool = scan.Pool(cli, Path(root) / ('custom' if name else 'default'), b's')
            try:
                with pool.member.open('xb') as f:
                    f.truncate(256 << 20)
                pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount',
                         '--devices', pool.member)
                pool.mount('initial', *(['--fs-name', name] if name else []))
                identity = pool.status()['pool_uuid']
                pid = pool.owner.pid
                expected = name or 'tidefs'
                assert_source(pool.mnt, expected, 'initial root')
                witness = pool.mnt / 'witness'
                witness.write_bytes(b'current root\n')
                pool.ctl('filesystem', 'create', f'{pool.name}/child', '--no-mount')
                child = pool.row / 'child'
                child.mkdir()
                for read_only in (True, False):
                    unmount(pool, pool.name)
                    pool.ctl('fs', 'mount', pool.name, pool.mnt,
                             *(['--read-only'] if read_only else []))
                    assert pool.owner.pid == pid and pool.owner.poll() is None
                    status = pool.status()
                    assert (status['pid'], status['pool_uuid']) == (pid, identity), status
                    assert witness.read_bytes() == b'current root\n'
                    assert_source(pool.mnt, 'tidefs' if reference else expected,
                                  f'replacement root read-only={read_only}')
                pool.ctl('fs', 'mount', f'{pool.name}/child', child)
                assert_source(child, 'tidefs', 'named attachment')
                pool.export()
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', action='store_true', help='require the old source reset')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    run(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.reference)
