#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check normal mounted overlay selection, process cuts, and exact cold state."""
import contextlib
import errno
import hashlib
import json
import os
import re
import shutil
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


cli, inspector, scratch = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
assert os.geteuid() == 0
assert os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
assert scratch.is_mount() and Path('/run/tidefs').is_mount()
connections = Path('/sys/fs/fuse/connections')
assert not list(connections.iterdir())
env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='41' * 32, TIDEFS_QA_ORDERED_SYNC='1')
# raw_receipt_wire: align the Store header end, then skip the span copies.
span = ((270336 + 80 + 4095) // 4096) * 4096
selectors = tuple(span + slot * 4096 for slot in (2, 3, 4))


def command(*args, environment=env):
    p = sp.run(args, env=environment, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, (args, p.stderr, p.stdout)
    return p.stdout.strip()


def digest(member):
    with member.open('rb') as disk:
        return hashlib.file_digest(disk, 'sha256').digest()


def slots(member):
    with member.open('rb') as disk:
        result = [os.pread(disk.fileno(), 216, offset) for offset in selectors]
    assert all(len(copy) == 216 and copy != bytes(216) for copy in result)
    return result


def payload(index):
    return hashlib.shake_256(f'f{index:04}'.encode()).digest(16384)


def write_wave(mount, indices):
    files = []
    try:
        for index in indices:
            fd = os.open(mount / f'f{index:04}', os.O_RDWR)
            files.append(fd)
            body = payload(index)
            assert os.write(fd, body) == len(body)
        return files
    except BaseException:
        for fd in files:
            os.close(fd)
        raise


def run(area):
    pool = area.name
    mount = area / 'mount'
    mount.mkdir()

    @contextlib.contextmanager
    def loop(member):
        dev = command('losetup', '--find', '--show', member)
        try:
            assert Path(command('losetup', '-n', '-O', 'BACK-FILE', dev)).samefile(member)
            yield dev
        finally:
            assert Path(command('losetup', '-n', '-O', 'BACK-FILE', dev)).samefile(member)
            command('losetup', '-d', dev)

    @contextlib.contextmanager
    def mounted(dev, log, *, readonly=False, marker=None):
        args = [cli, 'pool', 'import', pool, '--foreground', '--devices', dev,
                '--mountpoint', mount, '-o', 'noatime']
        child = env.copy()
        if readonly:
            args.append('--read-only')
        if marker is not None:
            child.update(TIDEFS_QA_OVERLAY_RECORD='1', TIDEFS_QA_OVERLAY_STOP_BEFORE_NORMAL=str(marker))
        with log.open('xb') as out:
            owner = sp.Popen(args, env=child, stdin=sp.DEVNULL, stdout=out, stderr=out)
        try:
            deadline = time.monotonic() + 20
            while True:
                assert owner.poll() is None and time.monotonic() < deadline, log.read_text()
                if mount.is_mount():
                    status = sp.run([cli, 'pool', 'status', pool], env=env, text=True, capture_output=True, timeout=5)
                    if status.returncode == 0:
                        break
                    assert any(cause in status.stderr for cause in (
                        'no live owner manifest', 'live Pool owner busy or unavailable',
                    )), status.stderr
                time.sleep(.05)
            assert command('findmnt', '-nr', '-M', mount, '-o', 'FSTYPE') == 'fuse'
            yield owner
        except BaseException:
            print(log.read_text()[-12000:], flush=True)
            raise
        finally:
            if owner.poll() is None:
                owner.kill()
            owner.wait(timeout=15)
            if mount.is_mount():
                command('umount', '--lazy', '--no-canonicalize', mount)
        assert not list(connections.iterdir())

    def inspect(member, tag):
        cmd = [inspector, '--ignored', '--exact', 'reclaim_persistence::tests::inspect_overlay_cut_member', '--nocapture']
        out = command(*cmd, environment=env | {'TIDEFS_QA_OVERLAY_MEMBER': str(member), 'TIDEFS_QA_OVERLAY_POOL': pool})
        (area / f'{tag}.inspect').write_text(out)
        lines = [line for line in out.splitlines() if line.startswith('QA_OVERLAY_STATE ')]
        assert len(lines) == 1, out
        return json.loads(lines[0].split(' ', 1)[1])

    seed = area / 'seed'
    with seed.open('xb') as disk:
        disk.truncate(512 << 20)
    with loop(seed) as dev:
        for attempt in range(10):
            args = [cli, 'pool', 'create', '--no-mount', pool, '--devices', dev]
            result = sp.run(args, env=env, text=True, capture_output=True, timeout=30)
            if result.returncode == 0:
                break
            assert attempt < 9 and 'is locked by another holder' in result.stderr, result.stderr
            time.sleep(.15)
        with mounted(dev, area / 'seed.log') as owner:
            for i in range(384):
                (mount / f'f{i:04}').touch(exist_ok=False)
            fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            files = write_wave(mount, range(32))
            try:
                for fd in files:
                    os.fsync(fd)
            finally:
                for fd in files:
                    os.close(fd)
            command(cli, 'pool', 'export', pool)
            assert owner.wait(timeout=20) == 0
    before_sha = digest(seed)
    old = inspect(seed, 'old')
    assert digest(seed) == before_sha
    assert old['queue_bytes'] > 65536 and old['groups'] >= 2, (old['queue_bytes'], old['groups'])
    old_slots = slots(seed)
    assert old_slots[0] == old_slots[1] == old_slots[2]
    candidates = {}
    for tag in ('ack', 'prepared', 'damage'):
        member = area / tag
        shutil.copyfile(seed, member)
        assert digest(member) == before_sha
        candidates[tag] = member
    damaged = None
    for tag, member in candidates.items():
        log = area / f'{tag}.log'
        marker = area / f'{tag}.armed'
        with loop(member) as dev:
            with mounted(dev, log, marker=marker) as owner:
                for i in range(80):
                    assert (mount / f'f{i:04}').read_bytes() == (payload(i) if i < 32 else b'')
                retained_inodes = {(mount / f'f{i:04}').stat().st_ino for i in range(32)}
                files = write_wave(mount, range(32, 80))
                try:
                    if tag == 'ack':
                        os.fsync(files[0])
                        owner.kill()
                        assert owner.wait(timeout=10) == -9
                    elif tag == 'prepared':
                        marker.touch(exist_ok=False)
                        try:
                            os.fsync(files[0])
                        except OSError as error:
                            assert error.errno in (errno.ENOTCONN, errno.EIO, errno.ECONNABORTED), error
                        else:
                            raise AssertionError('prepared but unselected fsync returned success')
                        assert owner.wait(timeout=10) == 99
                    else:
                        assert damaged is not None
                        with member.open('r+b', buffering=0) as disk:
                            offset = damaged['offset']
                            byte = os.pread(disk.fileno(), 1, offset)
                            assert len(byte) == 1
                            assert os.pwrite(disk.fileno(), bytes([byte[0] ^ 1]), offset) == 1
                            os.fsync(disk.fileno())
                            try:
                                os.fsync(files[0])
                            except OSError as error:
                                assert error.errno == errno.EIO, error
                            else:
                                raise AssertionError('fsync accepted an unchanged damaged page')
                            owner.kill()
                            assert owner.wait(timeout=10) == -9
                            assert os.pwrite(disk.fileno(), byte, offset) == 1
                            os.fsync(disk.fileno())
                finally:
                    if owner.poll() is None:
                        owner.kill()
                        owner.wait(timeout=10)
                    for fd in files:
                        try:
                            os.close(fd)
                        except OSError as error:
                            assert owner.poll() is not None
                            assert error.errno in (errno.ENOTCONN, errno.EIO), error
        text = log.read_text()
        after_slots = slots(member)
        at_cut = digest(member)
        got = inspect(member, tag)
        assert digest(member) == at_cut
        if tag == 'ack':
            assert after_slots[0] == after_slots[1] == after_slots[2] != old_slots[0]
            assert 'overlay=true' in text and 'pool_combined=true' in text, text
            plans = re.findall(r'^QA overlay plan index=([0-9a-f]{64}) edits=([0-9a-f]+)$', text, re.M)
            assert len(plans) == 1, plans
            index, edits = plans[0]
            assert len(edits) % 84 == 0 and len(edits) >= 84
            rows = {r[:64]: r for r in old['rows']}
            rows.update((edits[i:i+64], edits[i:i+84]) for i in range(0, len(edits), 84))
            assert got['rows'] == [rows[k] for k in sorted(rows)]
            assert got['index'] == index and got['root'] != old['root'] and got['tx'] > old['tx']
            assert got['groups'] > old['groups']
            assert all(item in got['maps'] for item in old['maps'])
            kept = [pair for pair in old['births'] if pair[0] in retained_inodes]
            assert len(kept) == len(retained_inodes) == 32, kept
            assert all(pair in got['births'] for pair in kept)
            edited = {int(edits[i:i+2], 16) for i in range(0, len(edits), 84)}
            damaged = next(page for page in old['pages'] if page['prefix'] not in edited and page in got['pages'])
            print(f'ACK queue_rows={len(got["rows"])} edits={len(edits)//84} retained_page={damaged["key"]}', flush=True)
        else:
            assert got == old, (tag, old['root'], got['root'], len(old['rows']), len(got['rows']))
            if tag == 'prepared':
                assert 'overlay=true' in text and 'QA overlay sealed prepare birth=' in text, text
                assert after_slots[:2] == old_slots[:2] and after_slots[2] != old_slots[2]
                print(f'PREPARED exact predecessor queue_rows={len(got["rows"])}', flush=True)
            else:
                assert after_slots == old_slots
                print(f'DAMAGE unchanged selected page refused queue_rows={len(got["rows"])}', flush=True)
        with loop(member) as dev:
            with mounted(dev, area / f'{tag}-readonly.log', readonly=True) as owner:
                assert len(list(mount.iterdir())) == 384
                for i in range(384):
                    assert (mount / f'f{i:04}').read_bytes() == (payload(i) if i < (80 if tag == 'ack' else 32) else b'')
                command(cli, 'pool', 'export', pool)
                assert owner.wait(timeout=20) == 0
        assert digest(member) == at_cut
        print(f'CUT_PASS {tag}', flush=True)
    assert digest(seed) == before_sha


root = Path(tempfile.mkdtemp(prefix='qacut', dir=scratch))
print(f'CUT_ARTIFACTS={root}', flush=True)
run(root)
