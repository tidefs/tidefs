#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check exported read-only selection through writable FUSE and ublk imports."""

import argparse
import errno
import importlib.util
import json
import os
import re
import shutil
import subprocess as sp
import tempfile
import time
from pathlib import Path


spec = importlib.util.spec_from_file_location('clone_fixture', Path(__file__).with_name('exported-clone-create.py'))
clone = importlib.util.module_from_spec(spec)
spec.loader.exec_module(clone)
fixture = clone.fixture
KEY = 'access.readonly'


def check_property(cli, pool, expected, *args):
    report = json.loads(fixture.run(cli, 'volume', 'get', pool + '/vol', KEY, *args, '--json'))
    assert report['ok'] and report['value'] is expected, report
    assert report['source'] == ('local' if expected else 'default'), report


def reopen(args, loop, work, case, *, selected, read_only=False):
    member = work / 'member'
    before = clone.digest(member)
    mnt, log = work / case, work / (case + '.log')
    mnt.mkdir()
    cli, pool = args.cli, args.pool
    flags = ['--read-only'] if read_only else []
    with log.open('xb') as f:
        owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', loop,
                          '--mountpoint', mnt, '--coherency', args.profile, *flags],
                         stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    try:
        fixture.wait_for(owner, log, mnt.is_mount)
        check_property(cli, pool, selected)
        assert (mnt / 'guard').read_bytes() == b'keep through exported resize retirement'
        clone.scrub(cli, pool)
        with clone.attachment(cli, pool, 'vol', work / (case + '-ublk.log')) as disk:
            assert fixture.run('blockdev', '--getro', disk).strip() == str(int(selected or read_only))
            fixture.volume_image(disk)
            if selected and not read_only:
                before_refusal = clone.digest(member)
                try:
                    with disk.open('r+b', buffering=0) as f:
                        os.pwrite(f.fileno(), b'X' * 4096, 0)
                except OSError as e:
                    assert e.errno in (errno.EROFS, errno.EPERM, errno.EACCES), e
                else:
                    raise AssertionError('read-only volume allowed pwrite in a writable Pool')
                assert clone.digest(member) == before_refusal
        fixture.run('udevadm', 'settle', '--timeout=10')
        fixture.run(cli, 'pool', 'export', pool)
        assert owner.wait(timeout=20) == 0, log.read_text()
    finally:
        fixture.stop(owner)
        if mnt.is_mount():
            fixture.run('umount', '-l', mnt)
    if read_only:
        assert clone.digest(member) == before
    print('REOPEN', case, 'property', selected, 'pool-read-only', read_only, flush=True)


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
        edit = ['volume', 'set', target, KEY + '=on', *devices, '--json']
        if phase == 'control':
            before = clone.digest(member)
            report = json.loads(fixture.run(args.control, *edit, expected=1))
            assert not report['ok'] and 'no space left on device' in report['error'], report
            check_property(args.control, pool, False, *devices)
            assert clone.digest(member) == before
            print('CONTROL-EXACT', report['error'], flush=True)
            return
        before = clone.digest(member)
        if phase == 'normal':
            for dataset, assignment, error in (
                ('missing', KEY + '=on', 'does not exist'),
                ('vol', 'layout.placement=single', 'placement'),
            ):
                report = json.loads(fixture.run(cli, 'volume', 'set', f'{pool}/{dataset}', assignment,
                                                *devices, '--json', expected=1))
                assert not report['ok'] and error in report['error'], report
                assert clone.digest(member) == before
            report = json.loads(fixture.run(cli, 'volume', 'set', target, KEY + '=-', *devices, '--json'))
            assert report['ok'] and report['clear'], report
            assert clone.digest(member) == before
        else:
            p = sp.run([args.tracer, cli, args.arm, cut, phase, '--', cli, *edit],
                       text=True, capture_output=True, timeout=60)
            assert p.returncode == 0 and not p.stdout and re.search(r'^CUT '+phase+r' ', p.stderr, re.M), p
            print(p.stderr.strip(), flush=True)
            selected = phase == 'after-publication'
            reopen(args, loop, work, 'cut-readonly', selected=selected, read_only=True)
            reopen(args, loop, work, 'cut-recover', selected=selected)
        if phase != 'after-publication':
            report = json.loads(fixture.run(cli, *edit))
            assert report['ok'] and report['value'] is True, report
        check_property(cli, pool, True, *devices)
        before = clone.digest(member)
        assert json.loads(fixture.run(cli, *edit))['ok']
        assert clone.digest(member) == before
        reopen(args, loop, work, 'selected-writable', selected=True)
        reopen(args, loop, work, 'selected-readonly', selected=True, read_only=True)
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
    parser.add_argument('--profile', required=True, choices=('strict', 'writeback'))
    parser.add_argument('--cuts', action='store_true')
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(args.scratch.iterdir()) and not fixture.run('losetup', '-j', args.source).strip()
    original = clone.digest(args.source)
    args.pool = 'offresize' + args.source.parent.name.rsplit('.', 1)[-1].lower()
    cases = [('control', None), ('normal', None)]
    if args.cuts:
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
    print('EXPORTED-VOLUME-PROPERTY-PASS')


if __name__ == '__main__':
    main()
