#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the live Pool's negotiated Linux directory cache policy."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
from pathlib import Path
import subprocess as sp
import tempfile
import time

spec = importlib.util.spec_from_file_location('reference', Path(__file__).with_name('directory-reference.py'))
reference = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reference)
workload = reference.workload
KEY = 'kernel_directory_cache'
NAMES = {'first': (0o640, 77), 'second': (0o644, 128), 'third': (0o600, 129)}


def mounted(path):
    targets = sp.check_output(['findmnt', '-rn', '-o', 'TARGET'], text=True, timeout=5)
    return str(path) in targets.splitlines()


def check(pool, phase, hosts, fixed, requests=None):
    expected = dict(host_fuse_mounts=hosts, listing_retention_mounts=fixed,
                    plus_child_retention_mounts=fixed)
    status = pool.status()
    assert status['pid'] == pool.owner.pid and status[KEY] == expected, status
    text = pool.status(text=True)
    line = '  kernel directory cache policy: ' + ' '.join(f'{key}={value}' for key, value in expected.items())
    assert text.splitlines().count(line) == 1, text
    assert KEY not in status['mounted_read_cache'] and KEY not in status['mounted_inode_cache'], status
    print(json.dumps(dict(phase=phase, policy=expected, requests=requests)), flush=True)


def start_without_carrier(pool):
    log = pool.row / 'unmounted.log'
    with log.open('xb') as out:
        pool.owner = sp.Popen([pool.cli, 'pool', 'import', pool.name, '--foreground', '--no-mount',
                               '--devices', pool.member], stdin=sp.DEVNULL, stdout=out,
                              stderr=sp.STDOUT, env=pool.env)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline and pool.owner.poll() is None:
        p = sp.run([pool.cli, 'pool', 'status', pool.name, '--json'], env=pool.env,
                   text=True, capture_output=True, timeout=5)
        if p.returncode == 0 and json.loads(p.stdout).get('pid') == pool.owner.pid:
            return
        time.sleep(.025)
    raise AssertionError(log.read_text())


def main(cli, scratch):
    workload.require_private_runtime()
    workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='dir-cache-status-', dir=scratch) as root, ExitStack() as stack:
        live = workload.Pool(cli, Path(root) / 'fixed', b'f')
        other = workload.Pool(cli, Path(root) / 'other', b'o')
        stack.callback(live.close)
        stack.callback(other.close)
        live.seed()
        other.seed()
        live.mount('seed-directory', '--options', 'noatime')
        reference.seed(live.mnt, NAMES)
        live.export()
        live.mount('fixed-buffered', '--read-only', '--options', 'noatime')
        other.mount('strict', '--read-only', '--coherency', 'strict', '--options', 'noatime')
        with reference.trace_instance() as instance:
            reqs = reference.trace_listing(instance, live.mnt / 'listing', NAMES, True)
        assert reqs == {'FUSE_OPENDIR': 1, 'FUSE_RELEASEDIR': 1}, reqs
        check(live, 'fixed-with-warm-listing', 1, 1, reqs)
        check(other, 'strict-neighbor', 1, 0)
        other.export()
        check(live, 'strict-neighbor-exported', 1, 1)
        live.export()

        start_without_carrier(other)
        check(other, 'unmounted-live-owner', 0, 0)
        other.ctl('filesystem', 'mount', other.name, other.mnt)
        check(other, 'writable-root', 1, 0)
        target = other.name + '/child'
        child = json.loads(other.ctl('dataset', 'create', 'filesystem', target, '--json'))
        path = Path(child['mountpoint'])
        (path / 'child-file').write_bytes(b'sibling')
        other.ctl('filesystem', 'umount', target)
        assert not mounted(path)
        other.ctl('filesystem', 'mount', target, path, '--read-only')
        assert mounted(path) and (path / 'child-file').read_bytes() == b'sibling'
        check(other, 'read-only-child-of-writable-owner', 2, 0)
        other.ctl('filesystem', 'umount', target)
        assert not mounted(path)
        check(other, 'child-detached', 1, 0)
        other.export()
        offline = json.loads(other.ctl('pool', 'status', other.name, '--devices', other.member, '--json'))
        assert offline['state'].upper() == 'EXPORTED' and KEY not in offline, offline
        print(json.dumps(dict(phase='exported-device-status', policy='absent')), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    args = p.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
