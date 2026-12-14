#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check explicit child unmount while a live root scrub owns the Pool."""

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime


def mount_id(path):
    # Read the kernel mount inventory without resolving a path through FUSE.
    output = sp.check_output(['findmnt', '-rn', '-o', 'ID,TARGET'], text=True, timeout=5)
    ids = [row.split(maxsplit=1)[0] for row in output.splitlines()
           if row.split(maxsplit=1)[1] == str(path)]
    assert len(ids) <= 1, (path, ids)
    return ids[0] if ids else None


def main(cli, scratch, refuse):
    require_private_runtime()
    configure('one')
    work = Path(tempfile.mkdtemp(prefix='unmount-busy-', dir=scratch))
    print('fixture:', work, flush=True)
    pool = Pool(cli, work / 'pool', b'g')
    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        pool.seed()
        arm, held, release = (work / name for name in ('arm', 'held', 'release'))
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        cleanup.callback(os.close, gate)
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MANIFEST='first',
                        TIDEFS_TEST_STALL_MEMBER=str(pool.member), TIDEFS_TEST_STALL_ARM=str(arm),
                        TIDEFS_TEST_STALL_READY=str(held), TIDEFS_TEST_STALL_RELEASE=str(release))
        pool.mount('held-live-scrub', '--options', 'noatime')
        child = pool.mnt / 'child'
        name = pool.name + '/child'
        pool.ctl('dataset', 'create', 'filesystem', name)
        original = mount_id(child)
        assert original is not None
        cleanup.callback(lambda: sp.run(['umount', '--lazy', '--no-canonicalize', child],
                                        check=True, timeout=10) if mount_id(child) is not None else None)
        payload = b'child unmount custody witness\n' * 8192
        with (child / 'file').open('xb', buffering=0) as writer:
            assert writer.write(payload) == len(payload)
            os.fsync(writer.fileno())

        def unmount(extended=False):
            args = ['filesystem', 'unmount', name]
            if extended:
                args.append('--json')
            return sp.run([cli, *args], env=pool.env, text=True, capture_output=True, timeout=20)

        with ThreadPoolExecutor(max_workers=2) as threads:
            arm.touch(exist_ok=False)
            scan = threads.submit(pool.ctl, 'pool', 'scrub', pool.name, '--json')
            try:
                deadline = time.monotonic() + 8
                while not held.exists():
                    assert not scan.done() and pool.owner.poll() is None
                    assert time.monotonic() < deadline, 'scrub did not reach the root content manifest'
                    time.sleep(.005)
                request = threads.submit(unmount, True)
                if refuse:
                    response = request.result(timeout=2)
                    assert response.returncode == 1, response
                    report = json.loads(response.stdout)
                    for field, value in {'ok': False, 'kind': 'owner_busy', 'command': 'filesystem',
                                         'operation': 'unmount', 'retryable': True}.items():
                        assert report[field] == value, report
                    text = unmount()
                    assert text.returncode == 1 and not text.stdout, text
                    assert 'retry filesystem unmount' in text.stderr, text
                else:
                    try:
                        response = request.result(timeout=2)
                    except TimeoutError:
                        pass
                    else:
                        raise AssertionError(('baseline did not wait for the owner', response))
                assert not scan.done() and mount_id(child) == original
            finally:
                assert os.write(gate, b'g') == 1
            scrub = json.loads(scan.result(timeout=15))
            assert scrub['state_source'] == 'live-owner' and scrub['pass'] and scrub['blocks_clean'] > 0
            closed = unmount(True) if refuse else request.result(timeout=15)
            assert closed.returncode == 0, closed
            receipt = json.loads(closed.stdout)
            assert receipt['ok'] and receipt['operation'] == 'unmount' and receipt['dataset'] == name, receipt
        assert mount_id(child) is None and mount_id(pool.mnt) is not None
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('read-only-reopen', '--read-only')
        if mount_id(child) is None:
            pool.ctl('filesystem', 'mount', name, str(child), '--read-only')
        assert mount_id(child) is not None and os.statvfs(child).f_flag & os.ST_RDONLY
        assert (child / 'file').read_bytes() == payload and pool.file.read_bytes() == pool.payload
        pool.ctl('filesystem', 'unmount', name)
        pool.export()
        print(f'unmount: {"retryable refusal" if refuse else "wait"} while scrub held the owner; exact reopen', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    verdict = parser.add_mutually_exclusive_group(required=True)
    verdict.add_argument('--expect-refusal', action='store_true')
    verdict.add_argument('--expect-wait', action='store_true')
    args = parser.parse_args()
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.expect_refusal)
