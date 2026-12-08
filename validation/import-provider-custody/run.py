#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold the import-record custody of a delegated operation across FUSE owner loss."""

import argparse
import fcntl
import hashlib
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import tempfile
import time


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('cli', type=Path)
parser.add_argument('--unfenced-control', action='store_true')
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
runtime = Path('/run/tidefs')
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', runtime, '-o', 'FSTYPE'], text=True).strip() == 'tmpfs'
assert not any(runtime.iterdir()), 'use a fresh private tmpfs for every run'
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('LD_PRELOAD', None)
name = 'custody' + secrets.token_hex(4)
payload = hashlib.shake_256(b'import provider custody').digest((256 << 10) + 171)


def ctl(*command):
    p = sp.run([cli, 'pool', *command], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, (command, p.stdout, p.stderr)


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').digest()


with tempfile.TemporaryDirectory(prefix='tidefs-provider-custody-') as scratch:
    scratch = Path(scratch)
    media = scratch / 'member'
    mountpoint = scratch / 'mount'
    mountpoint.mkdir()
    with media.open('xb') as f:
        f.truncate(128 << 20)
    ctl('create', name, '--file-devices', '--no-mount', '--devices', media)
    owner = None
    try:
        def start(phase, *flags, refused=False):
            global owner
            log = scratch / phase
            with log.open('xb') as out:
                owner = sp.Popen([cli, 'pool', 'mount', name, mountpoint, *flags, '--devices', media],
                                 env=env, stdout=out, stderr=sp.STDOUT)
            if refused:
                assert owner.wait(timeout=12) != 0 and not os.path.ismount(mountpoint), log.read_text()
                assert 'still has delegated member I/O in flight' in log.read_text(), log.read_text()
            else:
                until = time.monotonic() + 15
                while time.monotonic() < until and owner.poll() is None:
                    if os.path.ismount(mountpoint):
                        return
                    time.sleep(.025)
                raise AssertionError(log.read_text())

        start('initial')
        data = mountpoint / 'guard'
        with data.open('xb') as out:
            assert out.write(payload) == len(payload)
            out.flush()
            os.fsync(out.fileno())
        directory = os.open(mountpoint, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        records = [p for p in (runtime / 'import').iterdir() if p.read_bytes().strip() == str(owner.pid).encode()]
        assert len(records) == 1, records
        record = records[0]
        # A separate open description and dup use the same kernel custody as
        # the provider, without exposing test knobs or running a dummy write.
        with record.open('rb') as reservation:
            fcntl.flock(reservation, fcntl.LOCK_SH | fcntl.LOCK_NB)
            duplicate = os.dup(reservation.fileno())
        try:
            record_id = record.stat().st_ino
            previous = record.read_bytes()
            owner.kill()
            assert owner.wait(timeout=10) == -signal.SIGKILL
            sp.run(['umount', '--lazy', '--no-canonicalize', mountpoint], check=True, timeout=10)
            before = digest(media)
            if args.unfenced_control:
                start('unsafe-replacement-control', '--read-only')
                assert record.stat().st_ino != record_id
                assert data.read_bytes() == payload
                ctl('export', name)
                assert owner.wait(timeout=20) == 0
            else:
                start('blocked-writable', refused=True)
                start('blocked-read-only', '--read-only', refused=True)
                assert record.stat().st_ino == record_id and record.read_bytes() == previous
                assert digest(media) == before
        finally:
            os.close(duplicate)
        start('reopen', '--read-only')
        assert data.read_bytes() == payload
        ctl('export', name)
        assert owner.wait(timeout=20) == 0 and not os.path.ismount(mountpoint)
        assert not record.exists()
        print('unfenced control replaced a live provider record' if args.unfenced_control else
              'dead-owner imports refused until provider release; clean exact reopen passed')
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)
        if os.path.ismount(mountpoint):
            sp.run(['umount', '--lazy', '--no-canonicalize', mountpoint], check=True, timeout=10)
