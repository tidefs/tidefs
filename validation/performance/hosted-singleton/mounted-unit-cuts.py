#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check real FUSE process-loss cuts for the private content unit pilot."""

import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time

MIB = 1 << 20
DATA = hashlib.shake_256(b'committed candidate').digest(MIB)
GUARD = b'previous selected guard\n'


def command(*args, env=None):
    p = sp.run(args, env=env, text=True, capture_output=True, timeout=20)
    assert p.returncode == 0, (args, p.returncode, p.stdout, p.stderr)
    return p.stdout


def mounted(point):
    return sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=5).returncode == 0


def save(path, data):
    with path.open('wb', buffering=0) as f:
        assert f.write(data) == len(data)
        os.fsync(f.fileno())


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def scenario(cli, scratch, case, shim):
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_CONTENT_CHUNK_SIZE=str(MIB), TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='14' * 32)
    with tempfile.TemporaryDirectory(prefix='qa-unit-cut-', dir=scratch) as root:
        root = Path(root)
        point = root / 'mount'
        point.mkdir()
        member = root / 'member.img'
        with member.open('xb') as f:
            f.truncate(128 * MIB)
        name = 'qaunit' + secrets.token_hex(5)
        owner = actor = None

        def ctl(*args):
            return command(cli, *args, env=env)

        def mount(phase, readonly=False):
            nonlocal owner
            assert owner is None and not mounted(point)
            log = root / (phase + '.log')
            opts = ['--read-only'] if readonly else []
            cfg = dict(env)
            if case != 'strict':
                cfg['TIDEFS_EXPERIMENT_CONTENT_UNITS'] = '1'
            if phase == 'write' and case in ('before-batch', 'after-batch'):
                cfg['TIDEFS_EXPERIMENT_CONTENT_CUT'] = case
            if phase == 'write' and case == 'readback-eio':
                cfg.update(LD_PRELOAD=str(shim), TIDEFS_QA_UNIT_MEMBER=str(member))
            with log.open('xb') as out:
                owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                                  '-o', 'noatime', *opts, '--devices', member], env=cfg,
                                 stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
            end = time.monotonic() + 15
            while owner.poll() is None and time.monotonic() < end:
                if mounted(point):
                    status = sp.run([cli, 'pool', 'status', name], env=env, capture_output=True, timeout=5)
                    if status.returncode == 0:
                        return log
                time.sleep(.025)
            raise AssertionError(log.read_text())

        def export():
            nonlocal owner
            ctl('pool', 'export', name)
            assert owner.wait(timeout=10) == 0 and not mounted(point)
            owner = None

        def kill_owner():
            nonlocal owner
            assert owner.poll() is None
            owner.kill()
            assert owner.wait(timeout=10) == -signal.SIGKILL
            owner = None
            if mounted(point):
                command('umount', '--lazy', '--no-canonicalize', point)
            assert not mounted(point)

        try:
            ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
            log = mount('write')
            save(point / 'guard', GUARD)
            save(point / 'candidate', b'')
            sync_directory(point)
            os.write(2, f'CUT-BEGIN {case}\n'.encode())
            job = 'retry-writer' if case == 'readback-eio' else 'writer'
            actor = sp.Popen([sys.executable, __file__, job, point / 'candidate'], cwd=root)
            if case in ('before-batch', 'after-batch'):
                marker = f'content-unit-cut {case}\n'
                end = time.monotonic() + 10
                while marker not in log.read_text():
                    assert owner.poll() is None and actor.poll() is None and time.monotonic() < end, log.read_text()
                    time.sleep(.01)
                kill_owner()
                assert actor.wait(timeout=10) != 0
            elif case == 'readback-eio':
                assert actor.wait(timeout=10) == 0, log.read_text()
                assert log.read_text().count('unit-readback-fault after member fdatasync') == 1, log.read_text()
                assert owner.poll() is None
                os.write(2, b'CUT-END\n')
                kill_owner()
            else:
                assert actor.wait(timeout=10) == 0
                os.write(2, b'CUT-END\n')
                kill_owner()
            with member.open('rb') as image:
                raw = image.read(16 * MIB)
            assert (DATA[:64] in raw) == (case != "before-batch"), case
            has_mapping = False
            pos = -1
            while (pos := raw.find(b'VFSCMAN2', pos + 1)) != -1:
                if raw[pos + 40:pos + 44] == b'NIT2':
                    has_mapping = True
                    break
            assert has_mapping == (case in ('after-batch', 'after-fsync', 'readback-eio')), case
            mount('reopen', readonly=True)
            assert 'ro' in command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').strip().split(',')
            expected = DATA if case in ('strict', 'after-fsync') else b''
            assert (point / 'guard').read_bytes() == GUARD
            assert (point / 'candidate').read_bytes() == expected
            print(f'{case}: exact recovered candidate={len(expected)} mapping_on_media={int(has_mapping)}', flush=True)
            if case == 'after-fsync':
                clean = json.loads(ctl('pool', 'scrub', name, '--json'))
                assert clean['pass'] and clean['blocks_scanned'] > 0, clean
                at = raw.index(DATA[:64]) + 6 * (128 << 10)
                with member.open('r+b', buffering=0) as image:
                    old = os.pread(image.fileno(), 1, at)
                    assert len(old) == 1
                    assert os.pwrite(image.fileno(), bytes([old[0] ^ 1]), at) == 1
                    try:
                        fd = os.open(point / 'candidate', os.O_RDONLY | os.O_DIRECT)
                        try:
                            with mmap.mmap(-1, 4096) as buf:
                                assert os.preadv(fd, [buf], 8192) == len(buf)
                                assert buf[:] == DATA[8192:12288]
                        finally:
                            os.close(fd)
                        p = sp.run([cli, 'pool', 'scrub', name, '--json'], env=env,
                                   text=True, capture_output=True, timeout=20)
                        bad = json.loads(p.stdout)
                        assert p.returncode == 1 and not bad['pass'], (p, bad)
                        assert bad['blocks_corrupt'] + bad['blocks_unreadable'] > 0, bad
                        print(f'scrub: clean before fault; untouched read exact; corrupt/unreadable={bad["blocks_corrupt"] + bad["blocks_unreadable"]}', flush=True)
                    finally:
                        assert os.pwrite(image.fileno(), old, at) == 1
            export()
            if case == 'readback-eio':
                mount('retry')
                save(point / 'candidate', DATA)
                sync_directory(point)
                export()
                mount('check-retry', readonly=True)
                assert (point / 'guard').read_bytes() == GUARD
                assert (point / 'candidate').read_bytes() == DATA
                print('readback-eio: retry after reopen recovered exact bytes', flush=True)
                export()
        finally:
            for process in (owner, actor):
                if process is not None and process.poll() is None:
                    process.kill()
                    process.wait(timeout=10)
            if mounted(point):
                command('umount', '--lazy', '--no-canonicalize', point)
            assert not mounted(point)


def main():
    if len(sys.argv) == 3 and sys.argv[1] == 'retry-writer':
        fd = os.open(sys.argv[2], os.O_WRONLY)
        try:
            assert os.write(fd, DATA) == len(DATA)
            for i in range(2):
                try:
                    os.fsync(fd)
                except OSError as err:
                    print(f'writer: sync {i + 1} errno={err.errno}', flush=True)
                    assert err.errno == errno.EIO, err
                else:
                    raise AssertionError(f'failed epoch acknowledged on sync {i + 1}')
        finally:
            try:
                os.close(fd)
            except OSError as err:
                print(f'writer: close errno={err.errno}', flush=True)
                assert err.errno == errno.EIO, err
        return
    if len(sys.argv) == 3 and sys.argv[1] == 'writer':
        try:
            save(Path(sys.argv[2]), DATA)
        except OSError as err:
            print(f'writer: {err}', file=sys.stderr)
            raise SystemExit(1)
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('sha256')
    parser.add_argument('--readback-fault', type=Path, help='run only the seal failure case using this compiled shim')
    args = parser.parse_args()
    assert os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert command('findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE').strip() == 'tmpfs'
    assert not any(Path('/run/tidefs').iterdir())
    cli = args.cli.resolve(strict=True)
    assert hashlib.sha256(cli.read_bytes()).hexdigest() == args.sha256
    cases = ('readback-eio',) if args.readback_fault else ('strict', 'before-batch', 'after-batch', 'after-fsync')
    shim = args.readback_fault.resolve(strict=True) if args.readback_fault else None
    for case in cases:
        scenario(cli, args.scratch.resolve(strict=True), case, shim)


if __name__ == '__main__':
    main()
