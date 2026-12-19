#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check a killed offline extraction, public output, and exact sparse retry."""

import argparse
import json
import os
from pathlib import Path
import signal
import stat
import subprocess as sp
import tempfile
import time

from run import KEY_VAR, SOURCE_KEY, run, sha256

POOL = 'extract-cut'
PREFIX = b'offline extract cut: retained prefix'.ljust(65536, b'A')
TAIL = b'last selected chunk'
TAIL_AT = 2 * 1024 * 1024
EOF = 3 * 1024 * 1024


def wait_stopped(proc):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        state = os.waitid(os.P_PID, proc.pid, os.WSTOPPED | os.WEXITED | os.WNOHANG | os.WNOWAIT)
        if state is not None:
            assert state.si_code == os.CLD_STOPPED and state.si_status == signal.SIGSTOP, state
            return
        time.sleep(.025)
    raise AssertionError('extraction did not stop after the first real staging write')


def exercise(cli, work, shim, stock):
    env = dict(os.environ, **{KEY_VAR: SOURCE_KEY})

    def ctl(*args, check=True):
        return run(cli, *args, env=env, check=check)

    member = work / 'member.img'
    with member.open('xb') as f:
        f.truncate(256 * 1024 * 1024)
    created = ctl('pool', 'create', POOL, '--no-mount', '--file-devices', '--json', '--devices', member)
    uuid = json.loads(created.stdout)['pool_guid'].replace('-', '')
    claim = Path('/run/tidefs/import') / uuid
    mount = work / 'mount'
    mount.mkdir()
    name = f'{POOL}@save'
    with (work / 'owner.log').open('wb') as log:
        owner = sp.Popen([cli, 'pool', 'import', POOL, '--foreground', '--exit-on-unmount',
                          '--mountpoint', mount, '--devices', member], stdout=log, stderr=sp.STDOUT, env=env)
    try:
        deadline = time.monotonic() + 15
        while not os.path.ismount(mount) and owner.poll() is None and time.monotonic() < deadline:
            time.sleep(.025)
        assert os.path.ismount(mount), (work / 'owner.log').read_text()
        with (mount / 'payload').open('wb') as f:
            f.write(PREFIX)
            f.seek(TAIL_AT)
            f.write(TAIL)
            f.truncate(EOF)
            f.flush()
            os.fsync(f.fileno())
        run('sync', '-f', mount)
        ctl('snapshot', 'create', name)
        (mount / 'payload').write_bytes(b'different live contents')
        run('sync', '-f', mount)
        run('umount', mount)
        assert owner.wait(timeout=15) == 0, (work / 'owner.log').read_text()
    finally:
        if os.path.ismount(mount):
            run('umount', mount)
        if owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)
    assert not claim.exists(), claim
    sealed = sha256(member)
    directory = work / 'output'
    directory.mkdir()
    target = directory / 'snapshot-file'
    extract = ('snapshot', 'extract', name, '/payload', '--output', target, '--devices', member)
    with sp.Popen([cli, *extract], env=dict(env, LD_PRELOAD=str(shim)),
                  stdout=sp.PIPE, stderr=sp.PIPE) as subject:
        try:
            wait_stopped(subject)
            assert claim.is_file() and not target.exists(), (claim, target)
            if stock:
                [staged] = directory.glob('.tidefs-output-*/*')
                assert staged.read_bytes().startswith(PREFIX[:128]) and staged.stat().st_size < EOF
            else:
                assert not list(directory.iterdir()), list(directory.iterdir())
                # Confirm that the real staged bytes exist, with zero names.
                descriptors = (Path('/proc') / str(subject.pid) / 'fd').iterdir()
                [stage] = [p for p in descriptors if os.readlink(p).startswith(f'{directory}/#')]
                info = stage.stat()
                assert info.st_nlink == 0 and 0 < info.st_size < EOF, info
                with stage.open('rb') as f:
                    assert f.read(128) == PREFIX[:128]
        finally:
            if subject.poll() is None:
                subject.kill()
            stdout, stderr = subject.communicate(timeout=10)
        assert subject.returncode == -signal.SIGKILL and not stdout, (subject.returncode, stdout, stderr)
    assert not target.exists() and claim.is_file() and sha256(member) == sealed
    assert bool(list(directory.iterdir())) is stock, list(directory.iterdir())
    if stock:
        print('stock: killed extraction left a partial named stage, not a final file')
        return

    # Diagnostic reads must not replace the killed process's claim. Recover
    # with the explicit administrative path before retrying the extraction.
    refused = ctl(*extract, check=False)
    assert refused.returncode != 0 and claim.is_file() and not list(directory.iterdir()), refused
    ctl('pool', 'export', POOL, '--devices', member)
    assert not claim.exists(), claim
    with target.open('xb') as f:
        f.write(b'keep this file')
    exists = ctl(*extract, check=False)
    assert exists.returncode != 0 and target.read_bytes() == b'keep this file', exists
    target.unlink()

    # An occupied destination created after staging starts must also win.
    with sp.Popen([cli, *extract], env=dict(env, LD_PRELOAD=str(shim)),
                  stdout=sp.PIPE, stderr=sp.PIPE) as subject:
        try:
            wait_stopped(subject)
            assert claim.is_file() and not list(directory.iterdir())
            target.write_bytes(b'created during staging')
            subject.send_signal(signal.SIGCONT)
            stdout, stderr = subject.communicate(timeout=15)
            assert subject.returncode != 0 and not stdout and b'path already exists' in stderr, stderr
        finally:
            if subject.poll() is None:
                subject.kill()
                subject.wait(timeout=10)
    assert target.read_bytes() == b'created during staging' and not claim.exists()
    target.unlink()
    ctl(*extract)
    assert sorted(directory.iterdir()) == [target] and not claim.exists()
    assert target.read_bytes() == PREFIX.ljust(TAIL_AT, b'\0') + TAIL.ljust(EOF - TAIL_AT, b'\0')
    info = target.stat()
    assert stat.S_IMODE(info.st_mode) == 0o644 and info.st_blocks * 512 < EOF // 4, info
    assert sha256(member) == sealed, 'exported-member contents changed'
    print('fixed: no entries survived death; explicit recovery and sparse no-clobber retry passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'scratch', 'shim'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--stock', action='store_true')
    args = parser.parse_args()
    runtime = Path('/run/tidefs')
    if not __debug__ or not Path('/run').is_mount() or not runtime.is_dir() or any(runtime.iterdir()):
        parser.error('run with assertions enabled in a new private /run with empty /run/tidefs')
    os.umask(0o022)
    with tempfile.TemporaryDirectory(prefix='extract-cut-', dir=args.scratch.resolve(strict=True)) as tmp:
        exercise(args.cli.resolve(strict=True), Path(tmp), args.shim.resolve(strict=True), args.stock)


if __name__ == '__main__':
    main()
