#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser()
parser.add_argument('binary', type=Path)
parser.add_argument('--reference', type=Path, help='unchanged CLI expected to refuse these same media')
args = parser.parse_args()
ctl = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
chunk = 128 << 10
payload = hashlib.shake_256(b'tidefs mounted evacuation fixture').digest(40 * chunk)
with tempfile.TemporaryDirectory(prefix='tidefs-move-wave-') as scratch:
    scratch = Path(scratch)
    name = 'qamove' + secrets.token_hex(4)
    members = [scratch / f'member-{n}' for n in range(2)]
    active_members = members
    mount = scratch / 'mnt'
    mount.mkdir()
    log = scratch / 'mount.log'
    for member in members:
        with member.open('xb') as f:
            f.truncate(128 << 20)
    child = None
    removal = None
    preload = {}
    arm = scratch / 'armed'
    ready = scratch / 'held'
    interposer = scratch / 'hold.so'
    sp.run(['cc', '-shared', '-fPIC', '-o', interposer, Path(__file__).with_name('hold.c'), '-ldl'],
           check=True, timeout=30)
    preload = dict(LD_PRELOAD=str(interposer), TIDEFS_WAVE_ARM=str(arm),
                   TIDEFS_WAVE_READY=str(ready), TIDEFS_WAVE_MEMBER=str(members[1]))

    def cli(*row, code=0):
        p = sp.run([ctl, *row], env=env, text=True, capture_output=True, timeout=60)
        assert p.returncode == code, (row, p.returncode, p.stderr, p.stdout)
        return json.loads(p.stdout) if '--json' in row else p.stdout

    def mounted():
        return sp.run(['findmnt','-rn','-M',mount],stdout=sp.DEVNULL,timeout=8).returncode == 0

    def mount_pool(*flags, executable=ctl, refusal=None, mount_env=None):
        global child
        with log.open('wb') as out:
            child = sp.Popen([executable, 'pool', 'mount', name, mount, *flags, '--devices', *active_members],
                              stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=(env if mount_env is None else mount_env) | preload)
        if refusal:
            assert child.wait(timeout=15) != 0
            assert refusal in log.read_text(), log.read_text()
            assert not mounted()
            return
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and child.poll() is None:
            if mounted():
                try:
                    cli('pool','status',name)
                    return
                except AssertionError:
                    pass
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def export_pool():
        cli('pool','export',name)
        assert child.wait(timeout=15) == 0
        assert not mounted()

    def removal_markers():
        markers = []
        magic = b'TFSDRM3\0'
        for path in members:
            with path.open('rb') as member:
                primary = member.read(256 << 10)
                member.seek(-(256 << 10), os.SEEK_END)
                backup = member.read(256 << 10)
            for label in (primary, backup):
                start = label.index(magic)
                path_len = int.from_bytes(label[start + 52:start + 56], 'little')
                encoded = label[start:start + 56 + path_len + 32]
                assert encoded[56:-32] == os.fsencode(members[1])
                markers.append(encoded)
        return markers

    try:
        cli('pool','create',name,'--file-devices','--no-mount','--redundancy','replicated=1','--devices',*members)
        mount_pool()
        filename = mount / 'content'
        with filename.open('xb') as f:
            assert f.write(payload) == len(payload)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(mount,os.O_DIRECTORY|os.O_RDONLY)
        try: os.fsync(fd)
        finally: os.close(fd)
        cli('snapshot','create',name+'@before')
        arm.touch(exist_ok=False)
        removal = sp.Popen([ctl, 'device', 'remove', name, members[1]], env=env,
                            stdout=sp.PIPE, stderr=sp.PIPE)
        deadline = time.monotonic() + 15
        while not ready.exists() and time.monotonic() < deadline and removal.poll() is None:
            time.sleep(.025)
        assert ready.exists() and removal.poll() is None, 'no held removal intent sync'
        child.kill()
        assert child.wait(timeout=10) < 0
        removal.communicate(timeout=10)
        assert removal.returncode != 0, 'removal unexpectedly acknowledged before the cut'
        if mounted():
            sp.run(['umount', mount], check=True, timeout=10)
        preload.clear()
        before = removal_markers()
        readonly_refusal = 'read-only pool import refuses pending device removal'
        if args.reference:
            mount_pool(executable=args.reference.resolve(strict=True), refusal=readonly_refusal)
            assert removal_markers() == before
        mount_pool('--read-only', refusal=readonly_refusal)
        assert removal_markers() == before
        wrong_key = dict(env, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='24' * 32)
        mount_pool(refusal='probe mounted access.readonly:', mount_env=wrong_key)
        assert 'authentication' in log.read_text(), log.read_text()
        assert removal_markers() == before
        start = time.monotonic()
        mount_pool()
        elapsed = (time.monotonic() - start) * 1000
        assert filename.read_bytes()==payload
        assert cli('snapshot','scrub',name+'@before','--json')['pass']
        export_pool()
        active_members = members[:1]
        mount_pool('--read-only')
        assert filename.read_bytes()==payload
        assert cli('pool','scrub',name,'--json')['pass']
        assert cli('snapshot','scrub',name+'@before','--json')['pass']
        export_pool()
        print(json.dumps({'binary':ctl.name, 'recovery_mount_ms':round(elapsed,3),
                          'verified_bytes_after_reopen':len(payload)}), flush=True)
    except Exception:
        if log.exists(): print(log.read_text(), flush=True)
        raise
    finally:
        if removal is not None and removal.poll() is None:
            removal.kill()
            removal.wait(timeout=10)
        if child is not None and child.poll() is None:
            child.kill()
            child.wait(timeout=10)
        if mounted():
            sp.run(['umount',mount],check=True,timeout=10)
