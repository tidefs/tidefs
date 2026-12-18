#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify atomic exported volume rename and stable snapshot identity at history exhaustion."""

import argparse
import importlib.util
import json
import os
import re
import shutil
import subprocess as sp
import tempfile
import time
from pathlib import Path


# Reuse the same carrier and exact data oracle used to test clone creation.
spec = importlib.util.spec_from_file_location('clone_fixture', Path(__file__).with_name('exported-clone-create.py'))
clone = importlib.util.module_from_spec(spec)
spec.loader.exec_module(clone)
fixture = clone.fixture


def inventory(cli, pool, name, *devices):
    report = json.loads(fixture.run(cli, 'snapshot', 'list', pool, *devices, '--json'))
    assert len(report['volume_snapshots']) == 1, report
    row = report['volume_snapshots'][0]
    assert row['path'] == name + '@retained' and row['source'] == name, row
    assert row['source_kind'] == 'volume' and row['size'] == fixture.LOW, row
    return {key: value for key, value in row.items() if key not in ('path', 'source')}


def reopen(args, loop, work, case, snapshot, name, *, read_only, with_clone=False):
    member = work / 'member'
    before = clone.digest(member)
    mnt, log = work / case, work / (case + '.log')
    mnt.mkdir()
    cli, pool = args.cli, args.pool
    flags = ['--read-only'] if read_only else []
    if args.profile:
        flags += ['--coherency', args.profile]
    with log.open('xb') as f:
        owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', loop,
                          '--mountpoint', mnt, *flags], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    try:
        fixture.wait_for(owner, log, mnt.is_mount)
        names = sorted([name, 'derived'] if with_clone else [name])
        assert clone.volumes(cli, pool) == names
        assert inventory(cli, pool, name) == snapshot
        assert (mnt / 'guard').read_bytes() == b'keep through exported resize retirement'
        report = json.loads(fixture.run(cli, 'snapshot', 'scrub', f'{pool}/{name}@retained', '--json'))
        assert report['pass'] and report['payloads'] == 640, report
        for volume in names:
            with clone.attachment(cli, pool, volume, work / (case + '-' + volume.replace('/', '-') + '.log')) as disk:
                fixture.volume_image(disk)
        fixture.run('udevadm', 'settle', '--timeout=10')
        fixture.run(cli, 'pool', 'export', pool)
        assert owner.wait(timeout=20) == 0, log.read_text()
    finally:
        fixture.stop(owner)
        if mnt.is_mount():
            fixture.run('umount', '-l', mnt)
    if read_only:
        assert clone.digest(member) == before


def run_case(args, phase, cut):
    cli, pool = args.cli, args.pool
    work = Path(tempfile.mkdtemp(prefix=phase+'-', dir=args.scratch))
    member = work / 'member'
    shutil.copyfile(args.source, member)
    loop = fixture.run('losetup', '--find', '--show', member).strip()
    try:
        fixture.run('udevadm', 'settle', '--timeout=10')
        devices = ['--devices', loop]
        target = pool + '/vol'
        snapshot = inventory(args.control, pool, 'vol', *devices)
        move = ['volume', 'rename', target, pool + '/moved', *devices]
        if phase == 'control':
            before = clone.digest(member)
            p = sp.run([args.control, *move], text=True, capture_output=True, timeout=30)
            assert p.returncode == 1 and not p.stdout and 'no space left on device' in p.stderr, p
            assert clone.volumes(args.control, pool, *devices) == ['vol']
            assert inventory(args.control, pool, 'vol', *devices) == snapshot
            assert clone.digest(member) == before
            print('CONTROL-EXACT', p.stderr.strip(), flush=True)
            return
        if phase == 'normal':
            for source, dest, error in [('missing', 'moved', 'does not exist'),
                                        ('vol', 'vol', 'already exists'),
                                        ('vol', 'missing/moved', 'parent'),
                                        ('vol', 'vol/moved', 'not a filesystem')]:
                before = clone.digest(member)
                p = sp.run([cli, 'volume', 'rename', f'{pool}/{source}', f'{pool}/{dest}', *devices],
                           text=True, capture_output=True, timeout=30)
                assert p.returncode == 1 and not p.stdout and error in p.stderr.lower(), p
                assert clone.digest(member) == before
        else:
            p = sp.run([args.tracer, cli, args.arm, cut, phase, '--', cli, *move],
                       text=True, capture_output=True, timeout=60)
            assert p.returncode == 0 and not p.stdout and re.search(r'^CUT '+phase+r' ', p.stderr, re.M), p
            print(p.stderr.strip(), flush=True)
            visible = 'moved' if phase == 'after-publication' else 'vol'
            reopen(args, loop, work, 'cut-readonly', snapshot, visible, read_only=True)
            reopen(args, loop, work, 'cut-recover', snapshot, visible, read_only=False)
        if phase != 'after-publication':
            print('RENAMED', fixture.run(cli, *move).strip(), flush=True)
        before = clone.digest(member)
        p = sp.run([cli, *move], text=True, capture_output=True, timeout=30)
        assert p.returncode == 1 and not p.stdout and 'does not exist' in p.stderr, p
        assert clone.digest(member) == before
        reopen(args, loop, work, 'renamed-readonly', snapshot, 'moved', read_only=True)
        if phase == 'normal' and not args.profile:
            report = fixture.run(cli, 'snapshot', 'clone', 'create', pool + '/derived',
                                 pool + '/moved@retained', *devices)
            assert "source_snapshot='moved@retained'" in report, report
            reopen(args, loop, work, 'derived-readonly', snapshot, 'moved', read_only=True, with_clone=True)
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
    original = clone.digest(args.source)
    args.pool = 'offresize' + args.source.parent.name.rsplit('.', 1)[-1].lower()
    cases = [('control', None), ('normal', None)]
    if not args.profile:
        assert original == clone.PINNED and args.pool == 'offresize59dszjdp'
        sym = fixture.run('nm', '-an', '--demangle', args.cli)

        def offset(symbol):
            matches = re.findall(r'^([0-9a-f]+) [tT] ' + re.escape(symbol) + r'$', sym, re.M)
            assert len(matches) == 1, (symbol, matches)
            return matches[0]

        args.arm = offset('tidefs_pool_runtime::volume_retirement::retire_exported_named_history_overflow')
        cases += [('after-retirement', offset('tidefs_pool_runtime::PoolRuntime::publish_administrative_root')),
                  ('after-publication', offset('tidefs_pool_import::PoolImportOwner::export_offline'))]
    os.umask(0o077)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '9a' * 32
    fixture.run('mount', '-t', 'tmpfs', '-o', 'size=8m,mode=700', 'tmpfs', '/run/tidefs')
    try:
        for phase, cut in cases:
            run_case(args, phase, cut)
    finally:
        fixture.run('umount', '/run/tidefs')
    assert clone.digest(args.source) == original
    print('EXPORTED-VOLUME-RENAME-PASS')


if __name__ == '__main__':
    main()
