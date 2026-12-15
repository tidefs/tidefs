#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import json
import math
import os
from pathlib import Path
import secrets
import signal
import statistics
import subprocess as sp
import tempfile
import time


MIB = 1 << 20
PAYLOAD = hashlib.shake_256(b'detached filesystem payload').digest(16 * MIB)
CONTROL = hashlib.shake_256(b'surviving filesystem control').digest(128 << 10)
SUCCESSOR = b'new incarnation must not be retired'


def fill_mount(root):
    for i in range(128):
        # Every file is distinct and incompressible. Count only successful fsyncs.
        data = hashlib.shake_256(f'fill {i}'.encode()).digest(MIB)
        try:
            sync_file(root / f'fill-{i}', data)
        except OSError as exc:
            if exc.errno != errno.ENOSPC:
                raise
            return i * MIB
    raise AssertionError('128 MiB member accepted 128 MiB of new data')


def sync_file(path, data):
    with path.open('xb', buffering=0) as f:
        assert f.write(data) == len(data), path
        os.fsync(f.fileno())


def foreground_syncs(root, row, seconds, count):
    samples = []
    start = time.monotonic()
    for i in range(count):
        due = start + (i + 1) * seconds / count
        time.sleep(max(0, due - time.monotonic()))
        data = hashlib.shake_256(f'foreground {i}'.encode()).digest(4096)
        before = time.monotonic()
        sync_file(root / f'foreground-{i}', data)
        samples.append((time.monotonic() - before) * 1000)
    elapsed = time.monotonic() - start
    (row / 'foreground.json').write_text(json.dumps({
        'window_seconds': seconds, 'elapsed_seconds': elapsed, 'sync_ms': samples,
    }) + '\n')
    p95 = sorted(samples)[math.ceil(.95 * len(samples)) - 1]
    print(f'{row.name}: foreground={count}; elapsed={elapsed:.3f}s; '
          f'median={statistics.median(samples):.3f}ms; p95={p95:.3f}ms', flush=True)


def history(cli, row, destroy, idle_seconds, owner_loss, foreground_count):
    pool = 'destroyreuse' + secrets.token_hex(4)
    member = row / 'member'
    with member.open('xb') as f:
        f.truncate(128 * MIB)
    root, child = row / 'root', row / 'child'
    root.mkdir()
    child.mkdir()
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    owner = None

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

    def ok(*args):
        deadline = time.monotonic() + 3
        retries = 0
        while True:
            result = ctl(*args)
            if result.returncode == 0:
                if retries:
                    print(f'{row.name}: unmount owner busy retries={retries}', flush=True)
                return result.stdout
            # This refusal precedes teardown; never retry an uncertain unmount.
            assert (args[:2] == ('filesystem', 'umount')
                    and 'live Pool owner busy; retry filesystem unmount' in result.stderr
                    and time.monotonic() < deadline), result
            retries += 1
            time.sleep(.025)

    def start(phase):
        nonlocal owner
        log_path = row / f'{phase}.log'
        with log_path.open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--exit-on-unmount',
                              '--mountpoint', root, '--devices', member], env=env,
                             stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        deadline = time.monotonic() + 20
        while owner.poll() is None and time.monotonic() < deadline:
            if os.path.ismount(root):
                return
            time.sleep(.025)
        raise AssertionError(log_path.read_text())

    def stop():
        nonlocal owner
        ok('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not os.path.ismount(root)
        owner = None

    def kill_owner():
        nonlocal owner
        assert owner.poll() is None and not os.path.ismount(child)
        owner.kill()
        assert owner.wait(timeout=15) == -signal.SIGKILL
        # Detach the dead FUSE carrier, not the Pool. Do not repair or export.
        sp.run(['umount', root], check=True, timeout=15)
        assert not os.path.ismount(root)
        owner = None

    def create(name):
        return json.loads(ok('filesystem', 'create', name, '--json', '--no-mount'))['id']

    def verify_named(name, filename, data):
        ok('filesystem', 'mount', name, child)
        assert (child / filename).read_bytes() == data
        ok('filesystem', 'umount', name)

    def available():
        stat = os.statvfs(root)
        return stat.f_bavail * stat.f_frsize

    victim, successor = f'{pool}/victim', f'{pool}/successor'
    ok('pool', 'create', pool, '--no-mount', '--file-devices', '--devices', member)
    try:
        start('initial')
        old_id = create(victim)
        ok('filesystem', 'mount', victim, child)
        sync_file(child / 'payload', PAYLOAD)
        ok('filesystem', 'umount', victim)
        sync_file(root / 'control', CONTROL)
        before = available()
        if destroy:
            report = json.loads(ok('filesystem', 'destroy', victim, '--json'))
            assert report['ok'] and report['id'] == old_id, report
            assert create(victim) != old_id
            # Use the old name after recreation, but give both arms a new
            # dataset with the same contents and verify it after pressure.
            successor = victim
        else:
            create(successor)
        ok('filesystem', 'mount', successor, child)
        assert list(child.iterdir()) == []
        sync_file(child / 'witness', SUCCESSOR)
        ok('filesystem', 'umount', successor)
        if owner_loss:
            kill_owner()
        else:
            stop()
        start('reopen')
        assert (root / 'control').read_bytes() == CONTROL
        if not destroy:
            verify_named(victim, 'payload', PAYLOAD)
        verify_named(successor, 'witness', SUCCESSOR)
        # Match the wait or the offered foreground load. Start filling right
        # after the final foreground fsync; don't give that arm extra idle time.
        if foreground_count:
            foreground_syncs(root, row, idle_seconds, foreground_count)
        else:
            time.sleep(idle_seconds)
        after = available()
        synced = fill_mount(root)
        assert (root / 'control').read_bytes() == CONTROL
        for i in range(foreground_count):
            data = hashlib.shake_256(f'foreground {i}'.encode()).digest(4096)
            assert (root / f'foreground-{i}').read_bytes() == data
        verify_named(successor, 'witness', SUCCESSOR)
        print(f'{row.name}: available before={before} after={after}; synced={synced}', flush=True)
        return synced
    finally:
        for mount in (child, root):
            if os.path.ismount(mount):
                sp.run(['umount', mount], check=True, timeout=15)
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Check capacity after named filesystem destruction.')
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--idle-seconds', type=int, default=3,
                        help='equal idle time before fill in each arm (default: 3)')
    parser.add_argument('--owner-loss', action='store_true',
                        help='kill the mounted owner instead of exporting before reopen')
    parser.add_argument('--foreground-syncs', type=int, default=0,
                        help='pace this many 4 KiB file creates and fsyncs over the wait in each arm')
    parser.add_argument('--destroy-first', action='store_true',
                        help='run destroy before keep to check order effects')
    args = parser.parse_args()
    if args.idle_seconds < 0:
        parser.error('--idle-seconds must be nonnegative')
    if args.foreground_syncs < 0 or (args.foreground_syncs and not args.idle_seconds):
        parser.error('--foreground-syncs must be nonnegative and requires a positive wait')
    cli = args.cli.resolve(strict=True)
    run = Path(tempfile.mkdtemp(prefix='destroy-reuse-', dir=args.scratch.resolve(strict=True)))
    print(f'fixture: {run}', flush=True)
    keep, destroy = run / 'keep', run / 'destroy'
    keep.mkdir()
    destroy.mkdir()
    arms = [(keep, False), (destroy, True)]
    if args.destroy_first:
        arms.reverse()
    result = {removed: history(cli, row, removed, args.idle_seconds, args.owner_loss,
                               args.foreground_syncs) for row, removed in arms}
    kept, released = result[False], result[True]
    assert released >= kept + 8 * MIB, f'expected at least 8 MiB of new synced data: {kept=} {released=}'
