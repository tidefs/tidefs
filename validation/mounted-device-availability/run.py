#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import json
import mmap
import os
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path


parser = argparse.ArgumentParser(description='Test administrative exclusion and readmission on installed FUSE.')
parser.add_argument('binary', type=Path, help='installed tidefsctl')
ctl = parser.parse_args().binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('LD_PRELOAD', None)
payload = hashlib.shake_256(b'TideFS administrative exclusion control').digest(1 << 20)
post = hashlib.shake_256(b'TideFS successful readmission control').digest(1 << 18)


def synced_create(path, data):
    with path.open('xb') as f:
        assert f.write(data) == len(data)
        f.flush()
        os.fsync(f.fileno())
    fd = os.open(path.parent, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def expect_eio(action):
    try:
        action()
    except OSError as err:
        assert err.errno == errno.EIO, err
    else:
        raise AssertionError('write was admitted with one member offline')


def read_error_counts(member):
    # PoolLabelV1 stores the persisted read error count at byte 380 in each
    # 256 KiB label area. The owner itself verifies each label checksum.
    with member.open('rb', buffering=0) as f:
        backup = os.fstat(f.fileno()).st_size - (256 << 10)
        return [int.from_bytes(os.pread(f.fileno(), 8, label + 380), 'little')
                for label in (0, backup)]


def run(root):
    name = 'qaavailability' + secrets.token_hex(4)
    members = [root / f'member-{n}' for n in range(2)]
    mount = root / 'mount'
    mount.mkdir()
    for member in members:
        with member.open('xb') as f:
            f.truncate(128 << 20)
    log = root / 'owner.log'
    owner = None

    def cli(*args, code=0):
        proc = sp.run([ctl, *args], env=env, text=True, capture_output=True, timeout=30)
        assert proc.returncode == code, (args, proc.returncode, proc.stdout, proc.stderr)
        if '--json' in args:
            return json.loads(proc.stdout)
        return proc.stdout

    def mounted():
        return sp.run(['findmnt', '-rn', '-M', mount], stdout=sp.DEVNULL, timeout=8).returncode == 0

    def import_pool(*flags):
        nonlocal owner
        with log.open('wb') as out:
            owner = sp.Popen([ctl, 'pool', 'import', name, '--foreground', '--mountpoint', mount,
                              *flags, '--devices', *members], stdin=sp.DEVNULL, stdout=out,
                             stderr=sp.STDOUT, env=env)
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and owner.poll() is None:
            if mounted():
                try:
                    cli('pool', 'status', name)
                    typ, opts = sp.check_output(['findmnt', '-rn', '-o', 'FSTYPE,OPTIONS',
                                                 '-M', mount], text=True, timeout=8).split()
                    assert typ == 'fuse' and ('ro' if '--read-only' in flags else 'rw') in opts.split(',')
                    return
                except AssertionError:
                    pass
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def export_pool():
        nonlocal owner
        cli('pool', 'export', name)
        assert owner.wait(timeout=15) == 0 and not mounted()
        owner = None

    def roster(health, states):
        report = cli('device', 'status', name, '--json')
        assert report['health'] == health and report['members_missing'] == 0, report
        assert report['members_expected'] == report['members_present'] == 2, report
        rows = report['members']
        assert [row['device_index'] for row in rows] == [0, 1], report
        assert [row['operational_state'] for row in rows] == states, report
        assert all(row['present'] for row in rows), report
        return [row['device_guid'] for row in rows]

    def hashes():
        sums = []
        for member in members:
            with member.open('rb') as f:
                sums.append(hashlib.file_digest(f, 'sha256').hexdigest())
        return sums

    def exact_payload_offset(member, needle):
        with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            pos = media.find(needle)
            assert pos >= 0 and media.find(needle, pos + 1) == -1, member
            return pos

    def replace_byte(member, offset, old, new):
        with member.open('r+b', buffering=0) as f:
            assert os.pread(f.fileno(), 1, offset) == old
            assert os.pwrite(f.fileno(), new, offset) == 1
            os.fsync(f.fileno())

    first = mount / 'stable'
    denied = mount / 'denied'
    after = mount / 'readmitted'

    def refused_fuse_writes():
        before = hashes()
        expect_eio(lambda: synced_create(denied, b'not admitted'))
        assert not denied.exists()
        assert first.read_bytes() == payload and hashes() == before

    try:
        cli('pool', 'create', name, '--file-devices', '--no-mount', '--redundancy',
            'replicated=2', '--devices', *members)
        import_pool()
        synced_create(first, payload)
        cli('snapshot', 'create', name + '@retained')
        guids = roster('Online', ['Online', 'Online'])
        guid = guids[1]
        # The open handle predates exclusion; admission must not be cached in it.
        with first.open('r+b', buffering=0) as held:
            offline = cli('device', 'offline', name, guid, '--json')
            assert offline['status'] == 'completed' and offline['device_guid'] == guid, offline
            assert offline['operational_state'] == 'Offline' and offline['pool_health'] == 'Degraded', offline
            before = hashes()
            expect_eio(lambda: os.pwrite(held.fileno(), b'not admitted', 0))
            assert os.pread(held.fileno(), len(payload), 0) == payload and hashes() == before
        refused_fuse_writes()
        export_pool()
        import_pool()
        assert roster('Degraded', ['Online', 'Offline']) == guids
        refused_fuse_writes()
        print(json.dumps({'offline_generation': offline['topology_generation'],
                          'offline_reopen_verified_bytes': len(payload)}), flush=True)

        needle = payload[131072+633:131072+697]
        pos = exact_payload_offset(members[1], needle)
        original, corrupt = needle[:1], bytes([needle[0] ^ 0x80])
        clean = hashes()
        old_counters = read_error_counts(members[1])
        replace_byte(members[1], pos, original, corrupt)
        damaged = hashes()
        assert damaged[0] == clean[0] and damaged[1] != clean[1]
        refusal = cli('device', 'online', name, guid, '--json', code=1)
        assert refusal['status'] == 'refused' and refusal['device_guid'] == guid, refusal
        # The strict replica reader maps a failed frame read to this boundary
        # error; it need not expose the store's underlying checksum mismatch.
        assert refusal['message'].endswith((
            'strict read could not read every replicated placement target',
            'strict read found a corrupt replicated placement target',
        )), refusal
        assert hashes() == damaged and roster('Degraded', ['Online', 'Offline']) == guids
        print(json.dumps({'readmission_refusal': refusal['message'],
                          'damaged_media_unchanged': True}), flush=True)
        replace_byte(members[1], pos, corrupt, original)
        assert hashes() == clean
        online = cli('device', 'online', name, guid, '--json')
        assert online['status'] == 'completed' and online['device_guid'] == guid, online
        assert online['operational_state'] == online['pool_health'] == 'Online', online
        assert online['topology_generation'] == offline['topology_generation'] + 1, online
        assert online['verified_receipts'] > 0, online
        counters = read_error_counts(members[1])
        assert counters[0] == counters[1] > max(old_counters), (old_counters, counters)
        synced_create(after, post)
        export_pool()
        import_pool('--read-only')
        assert roster('Online', ['Online', 'Online']) == guids
        assert first.read_bytes() == payload and after.read_bytes() == post
        assert cli('pool', 'scrub', name, '--json')['pass']
        retained = root / 'retained'
        cli('snapshot', 'extract', name + '@retained', 'stable', '-o', retained)
        assert retained.read_bytes() == payload
        export_pool()
        print(json.dumps({'online_generation': online['topology_generation'],
                          'verified_receipts': online['verified_receipts'],
                          'read_error_counters': counters,
                          'verified_live_bytes': len(payload) + len(post),
                          'verified_snapshot_bytes': len(payload)}), flush=True)
    except Exception:
        if log.exists():
            print(log.read_text(), flush=True)
        raise
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)
        if mounted():
            sp.run(['umount', mount], check=True, timeout=10)


with tempfile.TemporaryDirectory(prefix='tidefs-device-availability-') as scratch:
    run(Path(scratch).resolve())
