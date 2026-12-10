#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import json
import os
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description='Check installed offline Pool destroy admission.')
parser.add_argument('binary', type=Path)
cli = parser.parse_args().binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
label_size = 256 << 10
member_size = 64 << 20


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, p
    return p


def hashes(members):
    sums = []
    for member in members:
        with member.open('rb') as f:
            sums.append(hashlib.file_digest(f, 'sha256').hexdigest())
    return sums


def data_hashes(members):
    sums = []
    start = label_size
    end = member_size - label_size
    # The only non-label bytes authorized to change are the 32-byte
    # retirement witness immediately before the first raw span selector.
    witness_offset = 274432 - 512
    for path in members:
        h = hashlib.sha256()
        with path.open('rb') as f:
            for begin, limit in ((start, witness_offset), (witness_offset + 32, end)):
                f.seek(begin)
                remaining = limit - begin
                while remaining:
                    data = f.read(min(remaining, 1 << 20))
                    assert data
                    h.update(data)
                    remaining -= len(data)
        sums.append(h.hexdigest())
    return sums


def run(root, zero):
    pool = 'qadestroy' + secrets.token_hex(4)
    mount = root / 'mount'
    mount.mkdir()
    members = [root / f'member-{n}' for n in range(2)]
    for member in members:
        with member.open('xb') as f:
            f.truncate(member_size)
    created = ctl('pool', 'create', pool, '--file-devices', '--no-mount',
                  '--redundancy', 'replicated=2', '--json', '--devices', *members)
    uuid = json.loads(created.stdout)['pool_guid']
    claim = Path('/run/tidefs/import') / uuid.replace('-', '')
    confirmation = ('--confirm-uuid', uuid)
    zero_args = ('--zero-superblock',) if zero else ()
    owner = None

    def destroy(*args, paths=members, expected=0):
        return ctl('pool', 'destroy', pool, '--json', *args, *zero_args,
                   '--devices', *paths, expected=expected)

    def refuse(label, reason, *args, paths=members):
        before = hashes(members)
        result = destroy(*args, paths=paths, expected=1)
        report = json.loads(result.stdout)
        assert report['ok'] is False and reason in report['error'], report
        assert hashes(members) == before
        print(f'{label}: unchanged', flush=True)

    def mounted():
        return sp.run(['findmnt','-rn','-M',mount], stdout=sp.DEVNULL, timeout=8).returncode == 0

    try:
        refuse('missing UUID', 'requires --confirm-uuid')
        refuse('force and wrong UUID', 'requires --confirm-uuid', '--force',
               '--confirm-uuid', '0' * 32)
        refuse('incomplete roster', 'exactly every current Pool member', *confirmation,
               paths=members[:1])
        assert not claim.exists()
        with (root / 'owner.log').open('wb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                              mount, '--devices', *members], env=env, stdout=out,
                             stderr=sp.STDOUT, stdin=sp.DEVNULL)
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and owner.poll() is None:
            if mounted() and sp.run([cli, 'pool', 'status', pool], env=env,
                                    capture_output=True, timeout=15).returncode == 0:
                break
            time.sleep(.025)
        assert mounted() and owner.poll() is None and claim.exists(), (root / 'owner.log').read_text()
        # Do not race these hashes with the owner publishing our own writes.
        lock = claim.read_bytes()
        refuse('live owner and exact UUID', 'mounted/imported destruction is fail-closed',
               '--force', *confirmation)
        assert mounted() and owner.poll() is None and claim.read_bytes() == lock
        with (mount / 'retained').open('xb') as f:
            f.write(hashlib.shake_256(b'Pool destruction must not zero data').digest(131072))
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted() and not claim.exists()
        owner = None
        data = data_hashes(members)
        before = hashes(members)
        report = json.loads(destroy(*confirmation, paths=list(reversed(members))).stdout)
        assert report['ok'] is True and report['redundant_label_areas_zeroed'] is zero, report
        assert all(report[k] is False for k in ('media_privacy_claimed', 'secure_erase_claimed',
                                                'sanitization_claimed', 'decommissioning_claimed'))
        assert hashes(members) != before and data_hashes(members) == data and not claim.exists()
        for member in members:
            with member.open('rb') as f:
                for offset in (0, member_size - label_size):
                    f.seek(offset)
                    area = f.read(label_size)
                    if zero:
                        assert area == bytes(label_size), (member, offset)
                    else:
                        assert area[8:24].hex() == uuid.replace('-', '') and area[297] == 2, (member,offset)
        destroyed = hashes(members)
        for flags in ((), ('--read-only',)):
            result = ctl('pool', 'import', pool, '--foreground', '--mountpoint', mount,
                         *flags, '--devices', *members, expected=1)
            assert ('no devices with valid tidefs labels' if zero else 'destroyed') in result.stderr.lower(), result
            assert not mounted() and not claim.exists() and hashes(members) == destroyed
        print(f'CONFIRMED-DESTROY zero={zero}: all four label areas verified, data regions unchanged', flush=True)
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        if mounted():
            sp.run(['umount', mount], check=True, timeout=10)


with tempfile.TemporaryDirectory(prefix='tidefs-destroy-admission-') as scratch:
    for zero in (False, True):
        root = Path(scratch) / str(zero)
        root.mkdir()
        run(root, zero)
