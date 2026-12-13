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
parser.add_argument('--retire', type=int, choices=[0, 1], default=1)
mode = parser.add_mutually_exclusive_group()
mode.add_argument('--live', action='store_true', help='finish removal without interrupting the owner')
mode.add_argument('--check-label-scan', action='store_true',
                  help='check retired-member discovery after uninterrupted removal')
mode.add_argument('--cut-projection', action='store_true', help='cut before the survivor stores the manifest')
mode.add_argument('--cut-receipt', action='store_true', help='cut after a survivor receipt append flush')
parser.add_argument('--chunks', type=int, choices=[40, 160], default=40)
args = parser.parse_args()
if args.cut_projection and args.retire != 0:
    parser.error('--cut-projection requires --retire 0')
live_removal = args.live or args.check_label_scan
if live_removal and args.reference:
    parser.error('--reference requires a pending removal')
ctl = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
chunk = 128 << 10
payload = hashlib.shake_256(b'tidefs mounted evacuation fixture').digest(args.chunks * chunk)
with tempfile.TemporaryDirectory(prefix='tidefs-move-wave-') as scratch:
    scratch = Path(scratch)
    name = 'qamove' + secrets.token_hex(4)
    members = [scratch / f'member-{n}' for n in range(2)]
    target = members[args.retire]
    survivor = members[1 - args.retire]
    active_members = members
    mount = scratch / 'mnt'
    mount.mkdir()
    log = scratch / 'mount.log'
    for member in members:
        with member.open('xb') as f:
            f.truncate((256 if args.chunks > 40 else 128) << 20)
    child = None
    removal = None
    preload = {}
    arm = scratch / 'armed'
    ready = scratch / 'held'
    interposer = scratch / 'hold.so'
    if not live_removal:
        sp.run(['cc', '-shared', '-fPIC', '-o', interposer, Path(__file__).with_name('hold.c'), '-ldl'],
               check=True, timeout=30)
        preload = dict(LD_PRELOAD=str(interposer), TIDEFS_WAVE_ARM=str(arm),
                       TIDEFS_WAVE_READY=str(ready))
        if args.cut_projection:
            preload['TIDEFS_WAVE_PROJECTION_MEMBER'] = str(survivor)
        else:
            preload['TIDEFS_WAVE_MEMBER'] = str(members[1])
            if args.cut_receipt:
                preload['TIDEFS_WAVE_RECEIPT_MEMBER'] = str(survivor)

    def cli(*row, code=0):
        p = sp.run([ctl, *row], env=env, text=True, capture_output=True, timeout=60)
        assert p.returncode == code, (row, p.returncode, p.stderr, p.stdout)
        return json.loads(p.stdout) if '--json' in row else p.stdout

    def mounted():
        return sp.run(['findmnt','-rn','-M',mount],stdout=sp.DEVNULL,timeout=8).returncode == 0

    def mount_pool(*flags, executable=ctl, refusal=None, mount_env=None):
        global child
        with log.open('wb') as out:
            child = sp.Popen([executable, 'pool', 'import', name, '--foreground', '--mountpoint', mount, *flags, '--devices', *active_members],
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

    def media():
        def digest(path):
            with path.open('rb') as f:
                return hashlib.file_digest(f, 'sha256').digest()
        return [digest(path) for path in members]

    def label_copies():
        label_size = 256 << 10
        for path in members:
            with path.open('rb') as member:
                yield member.read(label_size)
                member.seek(-label_size, os.SEEK_END)
                yield member.read(label_size)

    def removal_markers():
        markers = []
        magic = b'TFSDRM3\0'
        for label in label_copies():
            start = label.index(magic)
            path_len = int.from_bytes(label[start + 52:start + 56], 'little')
            encoded = label[start:start + 56 + path_len + 32]
            assert encoded[56:-32] == os.fsencode(target)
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
        before_stat = filename.stat()
        start = time.monotonic()
        if args.live:
            def refuse(needle):
                # The owner remains live and can reclaim raw objects. The
                # removal intent and roster changes belong to the labels.
                before = list(label_copies())
                p = sp.run([ctl, 'device', 'remove', name, target], env=env,
                           text=True, capture_output=True, timeout=30)
                assert p.returncode == 1 and needle in p.stderr, p
                assert 'refusing to fall back' in p.stderr, p
                assert list(label_copies()) == before, 'refused removal changed a member label'
                assert child.poll() is None, 'owner exited after refusing removal'

            cli('filesystem', 'umount', name)
            assert not mounted()
            refuse('removal needs the live writable root')
            cli('filesystem', 'mount', name, mount)
            assert mounted() and filename.read_bytes() == payload

            dataset = f'{name}/sibling'
            sibling = scratch / 'sibling'
            sibling.mkdir()
            cli('filesystem', 'create', dataset, '--no-mount')
            cli('filesystem', 'mount', dataset, sibling)
            try:
                assert os.path.ismount(sibling)
                refuse('removal needs the live writable root')
            finally:
                cli('filesystem', 'umount', dataset)
            assert not os.path.ismount(sibling) and mounted()
            assert filename.read_bytes() == payload
        if live_removal:
            start = time.monotonic()
            report = cli('device', 'remove', name, target)
            assert 'durable survivor topology commit' in report, report
            elapsed = (time.monotonic() - start) * 1000
        else:
            arm.touch(exist_ok=False)
            removal = sp.Popen([ctl, 'device', 'remove', name, target], env=env,
                                stdout=sp.PIPE, stderr=sp.PIPE)
            deadline = time.monotonic() + 15
            while not ready.exists() and time.monotonic() < deadline and removal.poll() is None:
                time.sleep(.025)
            assert ready.exists() and removal.poll() is None, 'owner did not reach the requested cut'
            if args.cut_projection:
                # The record write and its sync precede the parked manifest
                # write. Check the actual physical record headers on the survivor.
                import mmap
                with survivor.open('rb') as member, mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_READ) as media:
                    usage_key = bytes.fromhex('b7bd26550d860bd8eda5e052a123a7804fa58223fe7013326553aa64d333f030')
                    manifest_key = bytes.fromhex('a13a21809302d366133571659c7aa514ca50fe5ee3c9297431c3412373c246f2')
                    def record_present(key):
                        offset = media.find(key)
                        while offset >= 56:
                            if media[offset-56:offset-48] == b'VLOSREC1':
                                return True
                            offset = media.find(key, offset + 1)
                        return False
                    assert record_present(usage_key) and not record_present(manifest_key)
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
        if args.check_label_scan:
            before = media()
            status = 'TideFS label excluded from selected Pool topology'
            text = cli('pool', 'scan', '--devices', *members)
            assert f'  label: {status}' in text, text
            scanned = cli('pool', 'scan', '--json', '--devices', *reversed(members))
            rows = {Path(row['device_path']): row for row in scanned['devices']}
            removed = rows[target]
            assert removed['label_status'] == status, removed
            assert not removed['label_valid'] and not removed['has_tidefs_label'], removed
            assert removed['pool_guid'] is None and removed['device_guid'] is None, removed
            remaining = rows[survivor]
            assert remaining['pool_name'] == name and remaining['label_valid'], remaining
            assert remaining['device_count'] == 1 and remaining['device_index'] == 0, remaining
            assert media() == before
        active_members = [survivor]
        mount_pool('--read-only')
        assert filename.read_bytes() == payload
        after_stat = filename.stat()
        assert (after_stat.st_size, after_stat.st_blocks) == (before_stat.st_size, before_stat.st_blocks)
        assert cli('pool','scrub',name,'--json')['pass']
        assert cli('snapshot','scrub',name+'@before','--json')['pass']
        export_pool()
        print(json.dumps({'binary':ctl.name, 'elapsed_ms': round(elapsed, 3), 'retired': args.retire, 'live': live_removal,
                          'cut_projection': args.cut_projection, 'cut_receipt': args.cut_receipt,
                          **({} if live_removal else {'recovery_mount_ms': round(elapsed, 3)}),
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
