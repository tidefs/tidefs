#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check explicit managed-root shutdown after an actual FUSE close error."""
import argparse
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from time import monotonic, sleep

from cache_lifecycle import scan, unmount


ERROR = 'FUSE filesystem teardown: Input/output error (os error 5)'
FAULT = Path(__file__).parent.parent / 'mounted-volume-preparation' / 'fail-fuse-destroy.c'


def mounted(path):
    result = sp.run(['findmnt', '-rn', '--mountpoint', path], capture_output=True, timeout=5)
    assert result.returncode in (0, 1), result
    return result.returncode == 0


def command(pool, *args):
    return sp.run([pool.cli, *args], env=pool.env, text=True, capture_output=True, timeout=15)


def close_with_error(pool, target, arm):
    arm.touch()
    deadline = monotonic() + 8
    while True:
        result = command(pool, 'filesystem', 'unmount', target)
        assert result.returncode == 1, result
        if 'live Pool owner busy; retry filesystem unmount' not in result.stderr:
            break
        assert monotonic() < deadline and pool.owner.poll() is None, result
        sleep(.025)
    assert ERROR in result.stderr and not result.stdout, result
    log = (pool.row / 'live.log').read_text()
    assert not arm.exists() and log.count('QA: FUSE destroy member sync returned EIO') == 1, log
    print(result.stderr.strip(), flush=True)


def seed_file(path, data):
    with path.open('xb', buffering=0) as f:
        assert f.write(data) == len(data)
        os.fsync(f.fileno())
    fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def run(cli, scratch, reference):
    scan.require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='root-unmount-close-', dir=scratch) as root:
        work = Path(root)
        fault = work / 'fault.so'
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
                '-o', fault, FAULT, '-ldl'], check=True, timeout=30)
        for case in ('root', 'child'):
            pool = scan.Pool(cli, work / case, b'r')
            child = pool.row / 'child'
            arm = pool.row / 'arm'
            try:
                pool.seed()
                if case == 'child':
                    pool.mount('catalog')
                    pool.ctl('filesystem', 'create', f'{pool.name}/child', '--no-mount')
                    pool.export()
                pool.env.update(LD_PRELOAD=str(fault), TIDEFS_TEST_DESTROY_ARM=str(arm),
                                TIDEFS_TEST_DESTROY_MEMBER=str(pool.member))
                pool.mount('live')
                owner = pool.status()
                socket_path = Path(owner['socket_path'])
                if case == 'root':
                    # A busy, still attached primary cannot be retired.
                    with pool.file.open('rb') as held:
                        result = command(pool, 'filesystem', 'unmount', pool.name)
                        assert result.returncode == 1 and 'Device or resource busy' in result.stderr, result
                        assert held.read() == pool.payload
                    assert mounted(pool.mnt) and pool.status()['pid'] == owner['pid']
                    unmount(pool, pool.name)
                    assert not mounted(pool.mnt) and pool.status()['pid'] == owner['pid']
                    pool.ctl('filesystem', 'mount', pool.name, pool.mnt)
                    assert pool.file.read_bytes() == pool.payload and pool.status()['pid'] == owner['pid']
                    print('busy refusal and clean root detach both kept the original owner', flush=True)
                    target, mountpoint = pool.name, pool.mnt
                else:
                    child.mkdir()
                    target, mountpoint = f'{pool.name}/child', child
                    pool.ctl('filesystem', 'mount', target, mountpoint)
                    seed_file(child / 'payload', b'child sync witness\n')
                close_with_error(pool, target, arm)
                assert not mounted(mountpoint)
                if case == 'child' or reference:
                    assert pool.owner.poll() is None and pool.status()['pid'] == owner['pid']
                    if case == 'child':
                        # The sync error can fence shared I/O. Only the root
                        # attachment and owner lifetime are invariant here.
                        assert mounted(pool.mnt)
                        print('failed child close retained the root mount and owner', flush=True)
                    else:
                        print('reference: failed root close left the owner reachable without a root', flush=True)
                    # Teardown must still withhold the clean label after a
                    # recorded failure, even when requested separately.
                    result = command(pool, 'pool', 'export', pool.name)
                    assert result.returncode == 1 and ERROR in result.stderr, result
                assert pool.owner.wait(timeout=8) == 1
                assert not mounted(pool.mnt)
                assert not socket_path.exists() and not socket_path.with_name('owner.json').exists()
                result = command(pool, 'pool', 'status', pool.name, '--devices', pool.member, '--json')
                status = json.loads(result.stdout or result.stderr)
                assert result.returncode == 1 and status['state'] == 'ACTIVE' and status['owner_required'], status
                pool.owner = None
                for key in ('LD_PRELOAD', 'TIDEFS_TEST_DESTROY_ARM', 'TIDEFS_TEST_DESTROY_MEMBER'):
                    del pool.env[key]
                pool.mount('recovered')
                assert pool.status()['pool_uuid'] == owner['pool_uuid']
                assert pool.file.read_bytes() == pool.payload
                if case == 'child':
                    pool.ctl('filesystem', 'mount', target, child)
                    assert (child / 'payload').read_bytes() == b'child sync witness\n'
                pool.export()
                print(f'{case}: original EIO, ACTIVE label, exact reimport and clean export', flush=True)
            finally:
                if mounted(child):
                    sp.run(['umount', '--lazy', '--no-canonicalize', child], check=True, timeout=10)
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', action='store_true', help='require the old retained rootless owner')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    run(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.reference)
