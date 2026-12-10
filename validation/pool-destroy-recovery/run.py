#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import json
import os
import secrets
import signal
import subprocess as sp
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description='Cut an installed Pool destroy after backup fsync.')
parser.add_argument('binary', type=Path)
parser.add_argument('fault_hook', type=Path)
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
hook = args.fault_hook.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
member_size, label_size = 64 << 20, 256 << 10


def ctl(*args, expected=0, override=None):
    p = sp.run([cli, *args], env=dict(env, **(override or {})), text=True,
               capture_output=True, timeout=25)
    assert p.returncode == expected, p
    return p


def digest(paths, labels=True):
    sums = []
    for path in paths:
        h = hashlib.sha256()
        with path.open('rb') as f:
            if not labels:
                f.seek(label_size)
            remaining = member_size if labels else member_size - 2 * label_size
            while remaining:
                data = f.read(min(remaining, 1 << 20))
                assert data
                h.update(data)
                remaining -= len(data)
        sums.append(h.hexdigest())
    return sums


def areas(paths):
    for path in paths:
        with path.open('rb') as f:
            primary = f.read(label_size)
            f.seek(member_size - label_size)
            yield primary, f.read(label_size)


def mounted(path):
    return sp.run(['findmnt', '-rn', '-M', path], stdout=sp.DEVNULL, timeout=8).returncode == 0


def run(root, initialized, zero):
    pool = 'qadestroy' + secrets.token_hex(4)
    paths = [root / f'member-{n}' for n in range(2)]
    for path in paths:
        with path.open('xb') as f:
            f.truncate(member_size)
    mnt = root / 'mount'
    mnt.mkdir()
    members = ('--devices', *paths)
    source = ('pool', 'import', pool, '--foreground', '--mountpoint', mnt)
    create = ctl('pool', 'create', pool, '--no-mount', '--file-devices', '--json',
                 '--redundancy', 'replicated=2', *members)
    uuid = json.loads(create.stdout)['pool_guid']
    claim = Path('/run/tidefs/import') / uuid.replace('-', '')
    if initialized:
        log = root / 'owner.log'
        with log.open('wb') as out:
            owner = sp.Popen([cli, *source, *members], env=env, stdout=out, stderr=sp.STDOUT)
        try:
            until = time.monotonic() + 15
            while time.monotonic() < until and owner.poll() is None:
                if mounted(mnt):
                    break
                time.sleep(.025)
            assert mounted(mnt), log.read_text()
            with (mnt / 'prior').open('xb') as f:
                f.write(hashlib.shake_256(b'initialized before interrupted destroy').digest(131072))
                f.flush()
                os.fsync(f.fileno())
            ctl('pool', 'export', pool)
            assert owner.wait(timeout=15) == 0 and not mounted(mnt)
        finally:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=15)
            if mounted(mnt):
                sp.run(['umount', mnt], check=True, timeout=10)
    assert not claim.exists()
    data = digest(paths, labels=False)
    dest = ('pool', 'destroy', pool, '--confirm-uuid')
    zero_args = ('--zero-superblock',) if zero else ()
    cut = ctl(*dest, uuid, *zero_args, *members, expected=-signal.SIGKILL,
              override={'LD_PRELOAD': str(hook), 'TIDEFS_TEST_CUT_MEMBER': str(paths[1])})
    assert cut.stderr == 'CUT-AFTER-BACKUP-SYNC\n', cut
    assert all((p[297], b[297]) == (1, 2) for p, b in areas(paths))
    assert claim.exists()
    # Remove dead-host bookkeeping in this private /run: media, not a local
    # record, must enforce terminal state and authenticate the retry.
    claim.unlink()
    stranded = digest(paths)
    for flags in (('--read-only',), ()):
        for roster in (members, ('--devices', *reversed(paths)), ('--devices', paths[1])):
            imp = ctl(*source, *flags, *roster, expected=1)
            assert 'pool is destroyed' in imp.stderr.lower(), imp
            assert not mounted(mnt) and not claim.exists() and digest(paths) == stranded
    wrong = ctl(*dest, '0' * 32, '--force', *members, expected=1)
    assert 'requires --confirm-uuid' in wrong.stderr and digest(paths) == stranded, wrong
    incomplete = ctl(*dest, uuid, '--devices', paths[1], expected=1)
    assert 'exactly every current Pool member' in incomplete.stderr, incomplete
    assert digest(paths) == stranded and not claim.exists()
    ctl(*dest, uuid, *zero_args, '--devices', *reversed(paths))
    assert not claim.exists() and digest(paths, labels=False) == data
    for primary, backup in areas(paths):
        if zero:
            assert primary == backup == bytes(label_size)
        else:
            for label in (primary, backup):
                assert label[297] == 2 and label[8:24].hex() == uuid.replace('-', '')
    after = digest(paths)
    for flags in (('--read-only',), ()):
        imp = ctl(*source, *flags, *members, expected=1)
        assert ('no devices with valid tidefs labels' if zero else 'pool is destroyed') in imp.stderr.lower(), imp
        assert not mounted(mnt) and not claim.exists() and digest(paths) == after
    print(f'DESTROY-RETRY-EXACT initialized={initialized} zero={zero}', flush=True)


with tempfile.TemporaryDirectory(prefix='tidefs-destroy-recovery-') as scratch:
    for initialized, zero in ((False, False), (True, False), (True, True)):
        root = Path(scratch) / f'{initialized}-{zero}'
        root.mkdir()
        run(root, initialized, zero)
