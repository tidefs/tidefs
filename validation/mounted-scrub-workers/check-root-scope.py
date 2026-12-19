#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare live Pool scrub on the visible root against other mount layouts."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time


def run(cli, scratch, source, stock):
    sys.path.insert(0, str(source / 'validation' / 'mounted-ram-admission'))
    import run as scan

    scan.require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='scrub-root-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = scan.Pool(cli, work / 'pool', b'\x00')
        stack.callback(pool.close)
        parent = work / 'parent'
        parent.mkdir()
        original = parent / 'root'
        original.mkdir()
        direct = work / 'direct-child'
        direct.mkdir()
        attached = work / 'attached-root'
        attached.mkdir()
        pool.mnt = original
        child = pool.name + '/child'
        body = b'root-only scrub candidate\x00\xff\n' * 17000
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        pool.ctl('filesystem', 'create', child)
        with (original / 'payload').open('xb') as f:
            assert f.write(body) == len(body)
            f.flush()
            os.fsync(f.fileno())
        pool.export()

        def run_ctl(*args):
            return sp.run([cli, *args], env=pool.env, capture_output=True, timeout=30)

        def status():
            return json.loads(pool.ctl('pool', 'status', pool.name, '--json'))

        def unmount_root():
            deadline = time.monotonic() + 10
            while True:
                p = run_ctl('filesystem', 'umount', pool.name)
                if p.returncode == 0:
                    return
                assert p.returncode == 1 and time.monotonic() < deadline, p
                assert (b'was detached but its carrier is still draining;' in p.stderr
                        or b'live Pool owner busy; retry filesystem unmount' in p.stderr), p
                time.sleep(.025)

        def scrub(label, count=None, *, refused=False):
            uuid = status()['pool_uuid']
            outcome = None
            for json_output in (False, True):
                p = run_ctl('pool', 'scrub', pool.name, *(['--json'] if json_output else []))
                if refused:
                    assert p.returncode == 1, (label, p)
                    if json_output:
                        report = json.loads(p.stdout)
                        assert report['ok'] is False and report['pool_uuid'] == uuid, report
                        assert report['pool_name'] == pool.name and report['operation'] == 'scrub', report
                        assert 'root filesystem is not mounted' in report['error'], report
                        assert {'pass', 'scope', 'findings', 'blocks_scanned'}.isdisjoint(report), report
                    else:
                        assert not p.stdout and b'root filesystem is not mounted' in p.stderr, p
                elif json_output:
                    assert p.returncode == 0, (label, p)
                    report = json.loads(p.stdout)
                    assert report['pool_uuid'] == uuid and report['pool_name'] == pool.name, report
                    assert report['pass'] and report['scope'] == 'mounted-filesystem-content', report
                    assert not report['repair_attempted'] and not report['repair_writeback'], report
                    outcome = report['blocks_scanned']
                    if count is not None:
                        assert outcome == count, (label, report)
                else:
                    assert p.returncode == 0 and b'pass:        yes' in p.stdout, (label, p)
            print(f'{label}: ' + ('refused without scan' if refused else f'clean scan, {outcome} blocks'), flush=True)
            return outcome

        def member_digest():
            with pool.member.open('rb') as f:
                return hashlib.file_digest(f, 'sha256').digest()

        before = member_digest()
        pool.mount('ordinary', '--read-only')
        baseline = scrub('visible ordinary root')
        assert baseline > 0
        assert (original / 'payload').read_bytes() == body
        sp.run(['mount', '-t', 'tmpfs', '-o', 'size=1m', 'tmpfs', str(parent)], check=True, timeout=10)
        try:
            assert not original.exists(), original
            scrub('covered ordinary root', baseline, refused=not stock)
        finally:
            sp.run(['umount', str(parent)], check=True, timeout=10)
        scrub('uncovered ordinary root', baseline)
        pool.ctl('filesystem', 'umount', child)
        unmount_root()
        assert not scan.mounted(original) and pool.owner.poll() is None
        scrub('detached ordinary root', baseline, refused=not stock)
        pool.export()
        assert member_digest() == before

        pool.mnt = direct
        log = work / 'direct.log'
        with log.open('wb') as out:
            pool.owner = sp.Popen([cli, 'filesystem', 'probe-selected-root', child, direct,
                                   '--read-only', '--devices', pool.member], env=pool.env,
                                  stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and pool.owner.poll() is None:
            if scan.mounted(direct) and run_ctl('pool', 'status', pool.name).returncode == 0:
                break
            time.sleep(.025)
        else:
            raise AssertionError(log.read_text())
        assert not list(direct.iterdir())
        assert not scan.mounted(original)
        scrub('visible child only', 0, refused=not stock)
        pool.ctl('filesystem', 'mount', pool.name, attached, '--read-only')
        stack.callback(detach_on_failure, scan, attached)
        assert scan.mounted(attached) and (attached / 'payload').read_bytes() == body
        scrub('root attached after child', 0 if stock else baseline)
        unmount_root()
        pool.export()
        assert member_digest() == before
        print('read-only observations left exported member unchanged', flush=True)


def detach_on_failure(scan, path):
    if scan.mounted(path):
        sp.run(['umount', '--lazy', '--no-canonicalize', path], check=True, timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--source', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--stock', action='store_true', help='require the original scope mismatch')
    args = parser.parse_args()
    run(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.source,
        args.stock)


if __name__ == '__main__':
    main()
