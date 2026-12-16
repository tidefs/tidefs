#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import json
import os
import secrets
import signal
import subprocess as sp
import sys
import time
import tempfile
from pathlib import Path

parser = argparse.ArgumentParser(description="Cut a local mirror rebuild on fresh regular-file members.")
parser.add_argument("cli", type=Path, help="installed dynamically linked tidefsctl")
parser.add_argument("scratch", type=Path, help="existing private scratch directory outside the repo")
parser.add_argument("mode", choices=("blank", "prefix", "selector-before", "selector-after"))
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
mode = args.mode
row = Path(tempfile.mkdtemp(prefix=f"mirror-rebuild-{mode}-", dir=args.scratch.resolve(strict=True)))
print("fixture:", row, flush=True)
subprocess_env = dict(os.environ)
subprocess_env.pop("LD_PRELOAD", None)
sp.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-fPIC", "-shared",
        "-o", row / "cut.so", Path(__file__).with_name("cut.c"), "-ldl"],
       env=subprocess_env, check=True, timeout=15)
mnt = row / 'mnt'
mnt.mkdir()
missing, survivor, replacement = [row / name for name in ('missing.img','survivor.img','replacement.img')]
for path in (missing, survivor, replacement):
    with path.open('xb') as f:
        f.truncate(128 * 2**20)
pool = 's5rebuild' + secrets.token_hex(6)
env = dict(subprocess_env, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42'*32)
owner = None

def ctl(*args, ok=True):
    p = sp.run([cli,*args], text=True, capture_output=True, env=env, timeout=30)
    print('cli', args[0:2], p.returncode, p.stdout, p.stderr, flush=True)
    assert (p.returncode == 0) == ok, p
    return p.stdout


def mount(phase, paths, *flags):
    global owner
    assert owner is None and not os.path.ismount(mnt)
    log = row/(phase+'.log')
    mount_env = env
    if phase == 'recovery':
        mount_env = dict(env, LD_PRELOAD=str(row/'cut.so'), TIDEFS_TEST_CUT_MODE=mode,
                         TIDEFS_TEST_CUT_READY=str(row/'cut.ready'),
                         TIDEFS_TEST_CUT_CANDIDATE=str(replacement))
        if mode.startswith('selector-'):
            symbols = sp.check_output(['nm', '-S', '-C', '--defined-only', cli], text=True, timeout=30)
            hits = [line.split(maxsplit=3) for line in symbols.splitlines()
                    if line.endswith('PoolDatasetOwner::republish_filesystem_root_for_device_reconciliation')]
            assert len(hits) == 1 and len(hits[0]) == 4
            base, size = (int(value, 16) for value in hits[0][:2]); assert size
            mount_env.update(TIDEFS_TEST_CUT_SURVIVOR=str(survivor), TIDEFS_TEST_CUT_BINARY=str(cli),
                             TIDEFS_TEST_CUT_RANGE=f'{base:x}:{base+size:x}')
    with log.open('xb') as f:
        owner = sp.Popen([cli,'pool','import',pool,'--foreground','--mountpoint',mnt,*flags,'--devices',*paths],
                         stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT, env=mount_env)
    stop = time.monotonic() + 15
    while not os.path.ismount(mnt) and owner.poll() is None and time.monotonic() < stop:
        time.sleep(.025)
    assert os.path.ismount(mnt) and owner.poll() is None, (phase, log.read_text())
    typ, opts = sp.check_output(['findmnt','-n','-o','FSTYPE,OPTIONS','-M',mnt],text=True,timeout=6).split()
    assert typ == 'fuse' and ('ro' if '--read-only' in flags else 'rw') in opts.split(',')


def export():
    global owner
    ctl('pool','export',pool)
    assert owner.wait(timeout=12) == 0 and not os.path.ismount(mnt)
    owner = None


def write(path, data, mode):
    with path.open(mode) as f:
        f.write(data); f.flush(); os.fsync(f.fileno())
    fd = os.open(mnt,os.O_DIRECTORY|os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def inspect(member):
    with member.open('rb') as f:
        return hashlib.file_digest(f,'sha256').hexdigest()


old, new, later = (hashlib.shake_256(t).digest(128*1024+313) for t in (b'old',b'new',b'later'))
current = mnt/'payload'
try:
    ctl('pool','create',pool,'--file-devices','--no-mount','--redundancy','replicated=2','--devices',missing,survivor)
    mount('initial',(missing,survivor))
    write(current,old,'xb')
    ctl('snapshot','create',pool+'@retained')
    write(current,new,'wb')
    assert current.read_bytes() == new
    devices = json.loads(ctl('device','status',pool,'--json'))['members']
    missing_guid, survivor_guid = [d['device_guid'] for d in devices]
    export()
    # The absent member is intentionally not an input to any later command.
    absent = row/'detached.img'
    missing.rename(absent)
    survivor_before, blank = inspect(survivor),inspect(replacement)
    mount('recovery',(survivor,),'--read-only','--rebuild-only')
    assert current.read_bytes() == new
    try:
        write(mnt/'forbidden',b'no','xb')
    except OSError as e:
        assert e.errno == errno.EROFS, e
    else:
        raise AssertionError('write on the recovery-only FUSE mount succeeded')
    assert inspect(survivor) == survivor_before
    ctl('device','rebuild',pool,survivor_guid,replacement,'--json',ok=False)
    assert inspect(survivor) == survivor_before and inspect(replacement) == blank
    with (row/'first-command.log').open('xb') as output:
        req = sp.Popen([cli,'device','rebuild',pool,missing_guid,replacement,'--json'],
                       stdout=output, stderr=sp.STDOUT, env=env)
        try:
            stop = time.monotonic() + 8
            marker = row/'cut.ready'
            while not marker.exists() and req.poll() is None and time.monotonic() < stop:
                time.sleep(.005)
            assert marker.is_file() and req.poll() is None, (mode, req.poll())
            status = Path(f'/proc/{owner.pid}/status')
            stop = time.monotonic() + 4
            while time.monotonic() < stop and owner.poll() is None:
                state = next(line for line in status.read_text().splitlines() if line.startswith('State:')).split()[1]
                if state == 'T':
                    break
                time.sleep(.005)
            else:
                raise AssertionError(('fixture owner did not stop', owner.poll()))
            owner.kill()
            assert owner.wait(timeout=12) == -signal.SIGKILL
            owner = None
            assert req.wait(timeout=6) != 0, 'uncommitted rebuild was acknowledged'
        finally:
            if req.poll() is None:
                req.kill(); req.wait(timeout=6)
    sp.run(['fusermount3','-u',mnt],check=True,timeout=8)
    assert inspect(survivor) != survivor_before
    assert (inspect(replacement) == blank) == (mode == 'blank')
    print('observed cut', mode, flush=True)
    mount('resumed',(survivor,),'--read-only','--rebuild-only')
    assert current.read_bytes() == new
    resumed = json.loads(ctl('device','status',pool,'--json'))
    durable_guid = resumed['replacement']['new_device_guid']
    assert resumed['replacement']['complete'] is False
    assert resumed['replacement']['new_device_path'] == str(replacement)
    wrong = row / 'wrong.img'
    with wrong.open('xb') as f:
        f.truncate(replacement.stat().st_size)
    before = tuple(map(inspect, (survivor, replacement, wrong)))
    refused = json.loads(ctl('device','rebuild',pool,missing_guid,wrong,'--json',ok=False))
    assert refused['status'] == 'refused' and refused['topology_committed'] is False
    assert tuple(map(inspect, (survivor, replacement, wrong))) == before
    print('replay selected the persisted replacement GUID', durable_guid, flush=True)
    result = json.loads(ctl('device','rebuild',pool,missing_guid,replacement,'--json'))
    assert result['new_device_guid'] == durable_guid
    assert result['status']=='completed' and result['topology_committed'] is True
    assert result['namespace_read_only'] is True and result['objects_failed']==0
    assert current.read_bytes() == new and not (mnt/'forbidden').exists()
    assert result['objects_rebuilt'] == result['verified_receipt_count'] == result['objects_total'] > 0
    export()
    mount('successor',(survivor,replacement))
    devices = json.loads(ctl('device','status',pool,'--json'))
    assert devices['health']=='Online' and devices['access']=='ReadWrite'
    guids = {d['device_guid'] for d in devices['members']}
    assert guids == {survivor_guid, durable_guid}
    assert current.read_bytes() == new
    saved = row/'snapshot.out'
    ctl('snapshot','extract',pool+'@retained','payload','-o',saved)
    assert saved.read_bytes() == old
    write(mnt/'after-rebuild',later,'xb')
    scrub = json.loads(ctl('pool','scrub',pool,'--json'))
    assert scrub['pass'] and scrub['blocks_scanned'] > 0
    export()
    mount('fresh',(survivor,replacement),'--read-only')
    assert current.read_bytes() == new and (mnt/'after-rebuild').read_bytes() == later
    export()
    print('exact missing-member rebuild, retained snapshot and fresh writable successor verified',flush=True)
finally:
    if owner is not None:
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=12)
    if sp.run(['findmnt','-rn','-M',mnt],capture_output=True,timeout=8).returncode == 0:
        sp.run(['fusermount3','-u',mnt], check=True, timeout=8)
    assert not os.path.ismount(mnt)
