#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Trace the separate host writer on a disposable managed FUSE mount."""

import argparse
import errno
import hashlib
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import tempfile
import time


def main(cli, worker, scratch, fault):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    env = {key: value for key, value in os.environ.items()
           if not key.startswith('TIDEFS_') and key != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    name = 'qahostappend' + secrets.token_hex(4)
    payload = hashlib.shake_256(b'hosted coalesced append witness').digest(131072)
    with tempfile.TemporaryDirectory(prefix='append-', dir=scratch) as root:
        row = Path(root)
        point, member, runtime = (row / key for key in ('mount', 'member', 'io'))
        trace = row / 'worker.trace'
        point.mkdir()
        runtime.mkdir(mode=0o700)
        with member.open('xb') as file:
            file.truncate(256 << 20)
        owner = provider = None

        def ctl(*args):
            child = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
            assert child.returncode == 0, (args, child.stderr)

        def until(predicate, process, log):
            deadline = time.monotonic() + 10
            while not predicate():
                assert process.poll() is None and time.monotonic() < deadline, log.read_text()
                time.sleep(.025)

        def mount(stage, hosted=False, readonly=False):
            nonlocal owner
            args = ['--read-only'] if readonly else []
            options = dict(env, TIDEFS_EXPERIMENT_HOST_APPEND_WRITE=str(runtime)) if hosted else env
            log = row / f'{stage}.log'
            with log.open('xb') as output:
                owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                                  *args, '--devices', member], env=options, stdout=output, stderr=sp.STDOUT)
            def ready():
                return os.path.ismount(point) and sp.run([cli, 'pool', 'status', name], env=env,
                    capture_output=True, timeout=5).returncode == 0
            until(ready, owner, log)

        def export():
            ctl('pool', 'export', name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(point)

        try:
            ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
            if fault:
                mount('seed')
                (point / 'payload').touch(exist_ok=False)
                export()
            log = row / 'provider.log'
            with log.open('xb') as output:
                inject = ['-e', 'inject=splice:error=EIO:when=4'] if fault else []
                provider = sp.Popen(['strace', '-f', '-yy', '-o', trace, '-e', 'trace=splice,fsync,fdatasync',
                                     *inject, worker, runtime, '1'], env=env, stdout=output, stderr=sp.STDOUT,
                                    start_new_session=True)
            until((runtime / 'append-write').is_socket, provider, log)
            mount('hosted', hosted=True)
            if fault:
                fd = os.open(point / 'payload', os.O_RDWR)
                try:
                    assert os.write(fd, payload) == len(payload)
                    for _ in range(2):
                        try:
                            os.fsync(fd)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        else:
                            raise AssertionError('a partially transferred prefix reached fsync success')
                finally:
                    try:
                        os.close(fd)
                    except OSError as error:
                        assert error.errno == errno.EIO, error
                sp.run([cli, 'pool', 'export', name], env=env, capture_output=True, timeout=30)
                assert owner.wait(timeout=15) != 0 and not os.path.ismount(point)
                assert 'label export withheld' in (row / 'hosted.log').read_text()
            else:
                with (point / 'payload').open('xb', buffering=0) as file:
                    assert file.write(payload) == len(payload)
                    os.fsync(file.fileno())
                directory = os.open(point, os.O_DIRECTORY | os.O_RDONLY)
                try:
                    os.fsync(directory)
                finally:
                    os.close(directory)
                export()
            calls = trace.read_text().splitlines()
            transfers = [line for line in calls if 'splice(' in line and f'<{member}>' in line]
            assert transfers, '\n'.join(calls)
            if fault:
                assert len(transfers) == 2 and '= -1' not in transfers[0] and 'EIO' in transfers[1] and 'INJECTED' in transfers[1], transfers
            else:
                assert all('= -1' not in line for line in transfers), transfers
            assert not any(('fsync(' in line or 'fdatasync(' in line) and f'<{member}>' in line for line in calls)

            def digest():
                with member.open('rb') as media:
                    return hashlib.file_digest(media, 'sha256').digest()

            before = digest()
            mount('reopen', readonly=True)
            assert (point / 'payload').read_bytes() == (b'' if fault else payload)
            export()
            assert digest() == before
            if fault:
                print('partial worker transfer: fsync and retry returned EIO; label export withheld')
                print('read-only reopen returned the exact empty predecessor without changing the member')
            else:
                print(f'worker issued {len(transfers)} kernel transfers to the exact member without syncing it')
                print('qualified mounted file reopened byte-exact through the native read path')
        finally:
            if provider is not None and provider.poll() is None:
                os.killpg(provider.pid, signal.SIGTERM)
                provider.wait(timeout=5)
            if owner is not None and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=5)
            if sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=5).returncode == 0:
                sp.run(['umount', point], check=True, timeout=10)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'worker', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--partial-fault", action="store_true")
    args = parser.parse_args()
    main(*(path.resolve(strict=True) for path in (args.cli, args.worker, args.scratch)), args.partial_fault)
