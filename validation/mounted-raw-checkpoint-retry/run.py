# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import os
import re
import secrets
import signal
import struct
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from raw_inventory_probe import span_tip


parser = argparse.ArgumentParser(description='Exercise raw checkpoint transfer faults on Linux FUSE')
parser.add_argument('cli', type=Path)
parser.add_argument('scratch', type=Path)
parser.add_argument('--expect-fence', action='store_true', help='negative control on the old binary')
parser.add_argument('--staged', action='store_true', help='fail the readback after staging instead')
parser.add_argument('--short-stage', action='store_true', help='short-write the next inventory descriptor')
args = parser.parse_args()
if args.short_stage and args.staged:
    parser.error('--short-stage and --staged are mutually exclusive')
expect_fence = args.expect_fence or args.staged
cli = args.cli.resolve(strict=True)
case = Path(tempfile.mkdtemp(prefix='raw-checkpoint-read-', dir=args.scratch.resolve(strict=True)))
print('fixture:', case, flush=True)
image, mount, arm, live = (case / p for p in ('member', 'mnt', 'arm', 'live.log'))
pool = 'retry' + secrets.token_hex(5)
env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
mount.mkdir()
with image.open('xb') as f:
    f.truncate(64 << 20)
cut = case / 'incomplete-read.so'
sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
        Path(__file__).with_name('incomplete-read.c'), '-o', cut, '-ldl'], check=True, timeout=30)
loop = None
owner = None


def wait_for(test, label, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = test()
        if result:
            return result
        assert owner.poll() is None, (label, owner.poll())
        time.sleep(0.05)
    raise AssertionError(label)


def start(log, flags, extra):
    with log.open('xb') as out:
        process = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                            mount, '--coherency', 'strict', *flags, '--devices', loop],
                           env=env | extra, stdout=out, stderr=sp.STDOUT, stdin=sp.DEVNULL)
    return process


def stop():
    if owner is not None and owner.poll() is None:
        owner.send_signal(signal.SIGKILL)
        owner.wait(timeout=15)
    if sp.run(['findmnt', '-rn', '-M', mount], stdout=sp.DEVNULL, timeout=5).returncode == 0:
        sp.run(['umount', '-l', mount], check=True, timeout=15)


def selected_checkpoint():
    with image.open('rb', buffering=0) as f:
        words = [os.pread(f.fileno(), 88, offset) for offset in (274432, 278528)]
        if words[0] != words[1]:
            return None
        try:
            return span_tip(f.fileno(), words[0])
        except ValueError:
            return None


def selected_epoch():
    tip = selected_checkpoint()
    return 0 if tip is None else tip.generation


def newer_inventory(epoch):
    tip = selected_checkpoint()
    return tip is not None and tip.generation > epoch and tip.kind in ('full', 'held-full')


try:
    loop = sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=15).strip()
    sp.run(['udevadm', 'settle'], check=True, timeout=30)
    sp.run([cli, 'pool', 'create', pool, '--no-mount', '--zero', '--devices', loop],
           env=env, check=True, timeout=30)
    owner = start(live, [], {'LD_PRELOAD': str(cut), 'TIDEFS_TEST_CHECKPOINT_ARM': str(arm),
                            'TIDEFS_TEST_CHECKPOINT_MEMBER': loop,
                            'TIDEFS_TEST_CHECKPOINT_SHORT_STAGE': '1' if args.short_stage else '0',
                            'TIDEFS_TEST_CHECKPOINT_STAGED': '1' if args.staged else '0'})
    wait_for(lambda: os.path.ismount(mount), 'writable import')
    guard, path = mount / 'guard', mount / 'overwrite'
    data = b'independent committed guard'
    with guard.open('wb') as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    expected = None
    caught = None
    injection = (rb'FUSE CHECKPOINT SHORT STAGE epoch=(\d+) offset=(\d+) wrote=64'
                 if args.short_stage else rb'FUSE CHECKPOINT INCOMPLETE READ epoch=(\d+) offset=(\d+)')
    f = path.open('w+b', buffering=0)
    try:
        # Reach a selected inventory under normal file overwrite pressure.
        for i in range(600):
            predecessor = selected_checkpoint()
            # This fixture cuts an ordinary full checkpoint, not a detached
            # delta. Short-stage specifically needs an existing full base.
            allowed = ('full', 'held-full') if args.short_stage else ('genesis', 'sealed', 'full', 'held-full')
            if (predecessor is not None and predecessor.kind in allowed
                    and not arm.exists() and i and expected is not None):
                arm.touch()
            payload = bytes([i % 251]) * (128 << 10)
            try:
                assert f.write(payload) == len(payload)
                os.fsync(f.fileno())
                expected = payload
            except OSError:
                if not expect_fence or not re.search(injection, live.read_bytes()):
                    raise
            caught = re.search(injection, live.read_bytes())
            if caught:
                break
            f.seek(0)
        assert caught, 'no checkpoint read intercepted'
        assert not arm.exists()
        epoch_at_fault = int(caught[1])
        if expect_fence:
            wait_for(lambda: b'mounted checkpoint requires reopen' in live.read_bytes(), 'control did not fence')
            assert selected_epoch() == epoch_at_fault
            assert b'mounted checkpoint transfer deferred' not in live.read_bytes()
            if args.staged:
                assert b'verify raw checkpoint' in live.read_bytes()
            try:
                os.fsync(f.fileno())
            except OSError as error:
                assert error.errno == errno.EIO, error
            else:
                raise AssertionError('fenced owner acknowledged another fsync')
            print('old owner fenced before a successor selection', flush=True)
        else:
            wait_for(lambda: newer_inventory(epoch_at_fault), 'no same-owner full checkpoint retry')
            assert b'mounted checkpoint transfer deferred' in live.read_bytes()
            assert b'mounted checkpoint requires reopen' not in live.read_bytes()
            expected = b'R' * (128 << 10)
            f.seek(0)
            assert f.write(expected) == len(expected)
            os.fsync(f.fileno())
            assert path.read_bytes() == expected
            print(f'same-owner retry selected epoch {selected_epoch()} after injected epoch {epoch_at_fault}', flush=True)
    finally:
        try:
            f.close()
        except OSError as error:
            if not expect_fence or error.errno != errno.EIO:
                raise
    if not expect_fence:
        assert guard.read_bytes() == data
    stop()
    mount = case / 'cold'
    mount.mkdir()
    owner = start(case / 'cold.log', ['--read-only'], {})
    wait_for(lambda: os.path.ismount(mount), 'cold read-only import')
    assert (mount / 'guard').read_bytes() == data
    assert (mount / 'overwrite').read_bytes() == expected
    print('cold exact', flush=True)
finally:
    stop()
    if loop:
        sp.run(['losetup', '-d', loop], check=True, timeout=15)
    image.unlink(missing_ok=True)
