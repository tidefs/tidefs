#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check diagnostic bundle publication on Linux ext4."""

import argparse
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import signal
import stat
import subprocess as sp
import tempfile
import time


def wait_stopped(proc):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        event = os.waitid(os.P_PID, proc.pid, os.WSTOPPED | os.WEXITED | os.WNOHANG | os.WNOWAIT)
        if event is not None:
            assert event.si_code == os.CLD_STOPPED and event.si_status == signal.SIGSTOP, event
            return
        time.sleep(.025)
    raise AssertionError('diagnostic command did not stop after the partial bundle write')


def cut_stage(cli, output, shim, stock):
    output.mkdir()
    env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_TEST_CUT_BUNDLE='1')
    with sp.Popen([cli, 'diag', '--output', output], env=env, stdout=sp.PIPE, stderr=sp.PIPE) as proc:
        try:
            wait_stopped(proc)
            if stock:
                [staged] = output.iterdir()
                assert not staged.name.startswith('tidefs-diag-')
            else:
                assert not list(output.iterdir())
                fds = (Path('/proc') / str(proc.pid) / 'fd').iterdir()
                [staged] = [fd for fd in fds if os.readlink(fd).startswith(f'{output}/#')]
                assert staged.stat().st_nlink == 0
            assert stat.S_IMODE(staged.stat().st_mode) == 0o600
            partial = staged.read_bytes()
            assert len(partial) == 64 and partial.startswith(b'{\n  "schema_version":'), partial
        finally:
            if proc.poll() is None:
                proc.kill()
            stdout, stderr = proc.communicate(timeout=10)
        assert proc.returncode == -signal.SIGKILL and not stdout and not stderr, (stdout, stderr)
    assert bool(list(output.iterdir())) is stock, list(output.iterdir())
    if stock:
        assert staged.read_bytes() == partial
    print('stock: killed writer left a partial named file' if stock else
          'fixed: killed writer left neither staging entries nor a bundle')


def verify_json(path):
    assert stat.S_IMODE(path.stat().st_mode) == 0o600, path
    doc = json.loads(path.read_bytes())
    assert doc['redacted'] is True and doc['system']['hostname'] == 'redacted', path
    assert doc['schema_version'] and doc['report_source'] and doc['collected_at'], path
    return doc


def verify_publish(cli, work, shim):
    output = work / 'files'
    output.mkdir()
    guards = {}
    start = datetime.now(timezone.utc)
    for seconds in range(-2, 32):
        stamp = (start + timedelta(seconds=seconds)).strftime('%Y-%m-%dT%H-%M-%SZ')
        guard = output / f'tidefs-diag-{stamp}.json'
        guards[guard] = f'older bundle for {stamp}'.encode()
        guard.write_bytes(guards[guard])
    args = [cli, 'diag', '--output', output]
    # Start together, then verify both independent receipts and preserved
    # predecessors. The seeded unsuffixed names ensure at least one collision
    # for each command even if the wall clock crosses a second boundary.
    with sp.Popen(args, stdout=sp.PIPE, stderr=sp.PIPE) as first:
        second = sp.run(args, timeout=15, capture_output=True)
        first_out, first_err = first.communicate(timeout=15)
    added = set(output.iterdir()) - guards.keys()
    assert len(added) == 2 and first.returncode == second.returncode == 0
    assert not first_out and not second.stdout
    receipts = [first_err, second.stderr]
    for path in added:
        doc = verify_json(path)
        stem = f"tidefs-diag-{doc['collected_at'].replace(':', '-')}"
        assert output / f'{stem}.json' in guards and path.name.startswith(f'{stem}-')
        witness = f'support bundle written to {path}\n'.encode()
        assert sum(witness in receipt for receipt in receipts) == 1, (path, receipts)
    assert all(path.read_bytes() == old for path, old in guards.items())
    assert len(added) + len(guards) == len(list(output.iterdir()))
    print('numbered concurrent bundles were complete, redacted and mode 0600; predecessors unchanged')

    failed_sync = work / 'sync-error'
    failed_sync.mkdir()
    result = sp.run([cli, 'diag', '--output', failed_sync], timeout=15, capture_output=True,
                    env=dict(os.environ, LD_PRELOAD=str(shim),
                             TIDEFS_TEST_BUNDLE_SYNC_DIRECTORY=str(failed_sync)))
    [published] = failed_sync.iterdir()
    verify_json(published)
    assert result.returncode == 1 and not result.stdout and str(published).encode() in result.stderr
    assert b'directory sync failed' in result.stderr and b'support bundle written to' not in result.stderr
    print('a failed directory sync left one complete bundle and no success receipt')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'scratch', 'shim'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--stock', action='store_true')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    root = args.scratch.resolve(strict=True)
    kind = sp.check_output(['findmnt', '-rn', '-T', root, '-o', 'FSTYPE'], timeout=5).strip()
    assert kind == b'ext4', kind
    os.umask(0o022)
    with tempfile.TemporaryDirectory(prefix='diag-stage-', dir=root) as tmp:
        work = Path(tmp)
        cli, shim = args.cli.resolve(strict=True), args.shim.resolve(strict=True)
        cut_stage(cli, work / 'cut', shim, args.stock)
        verify_publish(cli, work, shim)


if __name__ == '__main__':
    main()
