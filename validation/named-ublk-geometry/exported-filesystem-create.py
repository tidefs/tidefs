#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise an exported named filesystem create on a pinned exhausted member."""

import argparse
import errno
import hashlib
import importlib.util
import json
import os
import re
import shutil
import subprocess as sp
import tempfile
import time
from pathlib import Path


spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('offline-resize-repeat.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)

KEY = 'TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'
PAYLOAD = hashlib.shake_256(b'exported named filesystem').digest(4096)
SOURCE_DIGEST = '449172d6ca9d7de41ae5002d1c862c1fcb77e4b60f92388e20656b4bb10fd5be'


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def inventory(cli, pool, *args):
    rows = json.loads(fixture.run(cli, 'filesystem', 'list', '--pool', pool, '--json', *args))
    return {row['path']: row for row in rows['items']}


def check_volume(cli, pool, work):
    volume = pool + '/vol'
    log = work / 'block.log'
    with log.open('xb') as f:
        owner = sp.Popen([cli, 'block', 'attach', volume], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)

    def lookup():
        p = sp.run([cli, 'pool', 'status', pool, '--json'], text=True, capture_output=True, timeout=10)
        status = json.loads(p.stdout)
        if p.returncode:
            assert status.get('kind') == 'owner_busy', p
            return None
        for attachment in status['block_attachments']:
            device = attachment.get('device')
            if attachment['volume'] == 'vol' and device and Path(device).is_block_device():
                return Path(device)
        return None

    try:
        disk = fixture.wait_for(owner, log, lookup)
        assert int(fixture.run('blockdev', '--getsize64', disk)) == fixture.LOW
        fixture.volume_image(disk)
        fixture.run(cli, 'volume', 'detach', volume)
        assert owner.wait(timeout=20) == 0 and not disk.exists(), log.read_text()
    finally:
        fixture.stop(owner)


def reopen(args, member, loop, work, case, *, present, read_only, file_state=None, verify_sibling=False):
    cli, pool = args.cli, args.pool
    target = pool + '/extra'
    work = work / case
    work.mkdir()
    root, child, log = work / 'root', work / 'child', work / 'mount.log'
    root.mkdir()
    child.mkdir()
    original = digest(member) if read_only else None
    flags = ['--read-only'] if read_only else []
    if args.profile:
        flags += ['--coherency', args.profile]
    with log.open('xb') as f:
        owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', loop,
                          '--mountpoint', root, *flags], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    try:
        fixture.wait_for(owner, log, root.is_mount)
        assert ('extra' in inventory(cli, pool)) == present
        assert (root / 'guard').read_bytes() == b'keep through exported resize retirement'
        if present:
            fixture.run(cli, 'filesystem', 'mount', target, child)
            assert child.is_mount()
            if file_state == 'read':
                assert [p.name for p in child.iterdir()] == ['payload']
                assert (child / 'payload').read_bytes() == PAYLOAD
            else:
                assert not list(child.iterdir())
                if file_state == 'write':
                    with (child / 'payload').open('xb') as f:
                        f.write(PAYLOAD)
                        f.flush()
                        os.fsync(f.fileno())
                    fd = os.open(child, os.O_RDONLY | os.O_DIRECTORY)
                    try:
                        os.fsync(fd)
                    finally:
                        os.close(fd)
                elif read_only:
                    try:
                        (child / 'wrong').mkdir()
                    except OSError as err:
                        assert err.errno == errno.EROFS, err
                    else:
                        raise AssertionError('read-only filesystem accepted mkdir')
            fixture.run(cli, 'filesystem', 'umount', target)
            assert not child.is_mount()
        if verify_sibling:
            scrub = json.loads(fixture.run(cli, 'snapshot', 'scrub', pool + '/vol@retained', '--json'))
            assert scrub['pass'] and scrub['payloads'] == 640, scrub
            check_volume(cli, pool, work)
        fixture.run(cli, 'pool', 'export', pool)
        assert owner.wait(timeout=20) == 0, log.read_text()
    finally:
        fixture.stop(owner)
        for mount in (child, root):
            if mount.is_mount():
                fixture.run('umount', '-l', mount)
    if read_only:
        assert digest(member) == original, 'read-only import changed the member'


def run_case(args, phase, cut):
    cli, pool = args.cli, args.pool
    volume, new_path = pool + '/vol', pool + '/extra'
    work = Path(tempfile.mkdtemp(prefix=phase + '-', dir=args.scratch))
    member = work / 'member'
    shutil.copyfile(args.source, member)
    loop = fixture.run('losetup', '--find', '--show', member).strip()
    try:
        fixture.run('udevadm', 'settle', '--timeout=10')
        devices = ['--devices', loop]
        create = ['filesystem', 'create', new_path, '--json', *devices]
        if phase == 'control':
            report = json.loads(fixture.run(args.control, *create, expected=1))
            assert not report['ok'] and 'no space left on device' in report['error'], report
            assert 'extra' not in inventory(args.control, pool, *devices)
            print('CONTROL-EXACT', report, flush=True)
            return
        if phase == 'normal':
            unchanged = digest(member)
            for target, key, reason in ((new_path, 'c9' * 32, 'authentication'),
                                        (pool, '9a' * 32, 'already exists'),
                                        (pool + '/missing/extra', '9a' * 32, 'does not exist'),
                                        (volume + '/extra', '9a' * 32, 'not a filesystem')):
                failed = sp.run([cli, 'filesystem', 'create', target, '--json', *devices],
                                env={**os.environ, KEY: key}, text=True, capture_output=True, timeout=30)
                report = json.loads(failed.stdout)
                assert failed.returncode == 1 and not report['ok'] and reason in report['error'], failed
                assert digest(member) == unchanged, target
            print('REFUSALS-UNCHANGED', flush=True)
        else:
            p = sp.run([args.tracer, cli, args.arm, cut, phase, '--', cli, *create],
                       text=True, capture_output=True, timeout=60)
            assert p.returncode == 0 and not p.stdout and re.search(r'^CUT '+phase+r' ', p.stderr, re.M), p
            print(p.stderr.strip(), flush=True)
            present = phase == 'after-publication'
            reopen(args, member, loop, work, 'cut-readonly', present=present,
                   read_only=True, verify_sibling=True)
            # The interrupted writer left active labels. A normal writable
            # import and clean export, not an offline fallback, permits retry.
            reopen(args, member, loop, work, 'cut-recover', present=present, read_only=False)
        if phase == 'after-publication':
            unchanged = digest(member)
            report = json.loads(fixture.run(cli, *create, expected=1))
            assert not report['ok'] and 'already exists' in report['error'], report
            assert digest(member) == unchanged
        else:
            report = json.loads(fixture.run(cli, *create))
            assert report['ok'] and report['id'] and report['name'] == 'extra', report
            print('CREATE', report, flush=True)
        reopen(args, member, loop, work, 'empty-readonly', present=True, read_only=True, verify_sibling=True)
        reopen(args, member, loop, work, 'write', present=True, read_only=False, file_state='write')
        reopen(args, member, loop, work, 'payload-readonly', present=True, read_only=True,
               file_state='read', verify_sibling=True)
        print('EXACT', phase, flush=True)
    finally:
        assert fixture.run('losetup', '-n', '-O', 'BACK-FILE', loop).strip() == str(member)
        fixture.run('losetup', '-d', loop)
        end = time.monotonic() + 10
        while fixture.run('losetup', '-j', member).strip():
            assert time.monotonic() < end, f'loop still bound to {member}'
            time.sleep(.05)
        member.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'control', 'tracer', 'source', 'scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('--profile', choices=('strict', 'writeback'))
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(args.scratch.iterdir()) and not fixture.run('losetup', '-j', args.source).strip()
    source_digest = digest(args.source)
    if args.profile:
        args.pool = 'offresize' + args.source.parent.name.rsplit('.', 1)[-1].lower()
        cases = [('control', None), ('normal', None)]
    else:
        assert source_digest == SOURCE_DIGEST
        args.pool = 'offresize59dszjdp'
        symbols = fixture.run('nm', '-an', '--demangle', args.cli)

        def offset(symbol):
            matches = re.findall(r'^([0-9a-f]+) [tT] ' + re.escape(symbol) + r'$', symbols, re.M)
            assert len(matches) == 1, (symbol, matches)
            return matches[0]

        args.arm = offset('tidefs_pool_runtime::volume_retirement::retire_exported_named_history_overflow')
        before = offset('tidefs_pool_runtime::PoolRuntime::create_dataset_with_initial_metadata')
        after = offset('tidefs_pool_import::PoolImportOwner::export_offline')
        cases = [('control', None), ('normal', None), ('after-retirement', before), ('after-publication', after)]


    os.umask(0o077)
    os.environ[KEY] = '9a' * 32
    fixture.run('mount', '-t', 'tmpfs', '-o', 'size=8m,mode=700', 'tmpfs', '/run/tidefs')
    try:
        for phase, cut in cases:
            run_case(args, phase, cut)
    finally:
        fixture.run('umount', '/run/tidefs')
    assert digest(args.source) == source_digest
    print('EXPORTED-FILESYSTEM-CREATE-PASS')


if __name__ == '__main__':
    main()
