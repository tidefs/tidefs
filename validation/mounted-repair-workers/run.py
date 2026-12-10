#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser()
parser.add_argument('binary', type=Path)
parser.add_argument('expected_threads', type=int, choices=[0, 2], nargs='?',
                    help='also assert the number of verification workers after repair')
args = parser.parse_args()
ctl = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
chunk = 128 << 10
payload = hashlib.shake_256(b'tidefs mounted repair worker fixture').digest(8 * chunk)
with tempfile.TemporaryDirectory(prefix='tidefs-repair-wave-') as scratch:
    scratch = Path(scratch)
    name = 'qarep' + secrets.token_hex(4)
    members = [scratch / f'member-{n}' for n in range(2)]
    mount = scratch / 'mnt'
    mount.mkdir()
    log = scratch / 'mount.log'
    for member in members:
        with member.open('xb') as f:
            f.truncate(128 << 20)
    child = None

    def cli(*row, code=0):
        p = sp.run([ctl, *row], env=env, text=True, capture_output=True, timeout=60)
        assert p.returncode == code, (row, p.returncode, p.stderr, p.stdout)
        return json.loads(p.stdout) if '--json' in row else p.stdout

    def mounted():
        return sp.run(['findmnt','-rn','-M',mount],stdout=sp.DEVNULL,timeout=8).returncode == 0

    def mount_pool(*flags):
        global child
        with log.open('wb') as out:
            child = sp.Popen([ctl, 'pool', 'import', name, '--foreground', '--mountpoint', mount, *flags, '--devices', *members],
                              stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=env)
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

    def threads():
        result = []
        for entry in Path(f'/proc/{child.pid}/task').glob('*/comm'):
            try:
                label = entry.read_text().strip()
            except FileNotFoundError:
                continue
            if label.startswith('tidefs-scrub-'):
                result.append(label)
        return sorted(result)

    def media_hashes():
        result = []
        for member in members:
            with member.open('rb') as f:
                result.append(hashlib.file_digest(f, 'sha256').hexdigest())
        return result

    def damage(member, index):
        needle = payload[index*chunk+633:index*chunk+697]
        with member.open('r+b',buffering=0) as f, mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ) as media:
            pos = media.find(needle)
            assert pos >= 0 and media.find(needle,pos+1) == -1, (member,index)
            assert os.pwrite(f.fileno(),bytes([needle[0] ^ 0x80]),pos) == 1
            os.fsync(f.fileno())
        return pos, needle[:1]

    try:
        cli('pool','create',name,'--file-devices','--no-mount','--redundancy','replicated=2','--devices',*members)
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
        assert not threads()
        before_clean = media_hashes()
        clean = cli('pool','repair',name,'--json',code=1)
        assert clean.get('state_source') == 'live-owner' and not clean['repair_attempted'], clean
        assert clean['refusal']['code'] == 'no-repair-needed' and clean['initial_scrub']['pass'], clean
        assert not threads() and media_hashes() == before_clean
        damage(members[1],1)
        damaged = media_hashes()
        assert damaged[0] == before_clean[0] and damaged[1] != before_clean[1]
        scrub = cli('pool','scrub',name,'--json',code=1)
        assert not scrub['pass'] and not scrub['repair_attempted'], scrub
        assert not threads() and media_hashes() == damaged
        start = time.monotonic()
        repair = cli('pool','repair',name,'--json')
        elapsed = (time.monotonic()-start)*1000
        assert repair['state_source']=='live-owner' and repair['repair_completed'], repair
        assert repair['comparison']['classification']=='SingleReplicaCorruption', repair
        assert repair['clean_source']['device_index']==0 and repair['corrupt_target']['device_index']==1, repair
        assert repair['previous_receipt_generation'] < repair['replacement_receipt_generation'], repair
        assert repair['reconciled_current_manifest_count']==1 and repair['reconciled_snapshot_manifest_count']==1, repair
        assert repair['authenticated_root_published'] and repair['re_scrub']['pass'], repair
        labels = threads()
        if args.expected_threads is not None:
            assert len(labels) == args.expected_threads, labels
        export_pool()
        mount_pool('--read-only')
        assert filename.read_bytes()==payload
        before_readonly = media_hashes()
        readonly = cli('pool','repair',name,'--json',code=1)
        assert readonly.get('state_source') == 'live-owner' and not readonly['repair_attempted'], readonly
        assert readonly['refusal']['code'] == 'read-only-owner', readonly
        assert media_hashes() == before_readonly and not threads()
        assert cli('pool','scrub',name,'--json')['pass']
        assert cli('snapshot','scrub',name+'@before','--json')['pass']
        export_pool()
        print(json.dumps({'binary':ctl.name, 'repair_ms':round(elapsed,3), 'workers':labels,
                          'verified_bytes_after_reopen':len(payload)}), flush=True)
    except Exception:
        if log.exists(): print(log.read_text(), flush=True)
        raise
    finally:
        if child is not None and child.poll() is None:
            child.kill()
            child.wait(timeout=10)
        if mounted():
            sp.run(['umount',mount],check=True,timeout=10)
