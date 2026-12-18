#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify deletion selection and reclaim of a populated volume or an unpromoted clone."""

import argparse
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


spec = importlib.util.spec_from_file_location('clone_fixture', Path(__file__).with_name('exported-clone-create.py'))
clone = importlib.util.module_from_spec(spec)
spec.loader.exec_module(clone)
fixture = clone.fixture
DOOMED = hashlib.shake_256(b'doomed volume exact bytes').digest(4096)


def reopen(args, loop, work, case, *, present, read_only):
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
        assert clone.volumes(cli, pool) == (['extra', 'vol'] if present else ['vol'])
        assert (mnt / 'guard').read_bytes() == b'keep through exported resize retirement'
        clone.scrub(cli, pool)
        with clone.attachment(cli, pool, 'vol', work / (case + '-guard.log')) as disk:
            fixture.volume_image(disk)
        if present and args.clone:
            with clone.attachment(cli, pool, 'extra', work / (case + '-clone.log')) as disk:
                fixture.volume_image(disk, first_page=clone.NEW_PAGE)
        elif present:
            with clone.attachment(cli, pool, 'extra', work / (case + '-victim.log'), size=8 << 20) as disk:
                with disk.open('rb', buffering=0) as f:
                    assert f.read(4096) == DOOMED
                    for _ in range((8 << 20) // 4096 - 1):
                        assert f.read(4096) == bytes(4096)
                    assert f.read(1) == b''
        for _ in range(80):
            reply = sp.run([cli, 'pool', 'status', pool, '--json'], text=True,
                           capture_output=True, timeout=10)
            status = json.loads(reply.stdout)
            if reply.returncode == 0:
                break
            assert status.get('kind') == 'owner_busy' and status.get('retryable'), reply
            time.sleep(.025)
        else:
            raise AssertionError('pool status remained busy')
        debt = status['volume_reclaim']
        if present or not read_only or case == 'finished':
            assert debt == {'pending_plans': 0, 'pending_objects': 0}, debt
        else:
            assert debt['pending_plans'] == 1 and debt['pending_objects'] >= 3, debt
            if args.clone:
                assert debt['pending_objects'] == 4, debt
        print(case, 'reclaim', debt, flush=True)
        fixture.run('udevadm', 'settle', '--timeout=10')
        fixture.run(cli, 'pool', 'export', pool)
        assert owner.wait(timeout=20) == 0, log.read_text()
    finally:
        fixture.stop(owner)
        if mnt.is_mount():
            fixture.run('umount', '-l', mnt)
    if read_only:
        assert clone.digest(member) == before


def delete(args, cli, devices, name='extra', *, expected_error=None):
    target = f'{args.pool}/{name}'
    if args.clone:
        command = ['snapshot', 'clone', 'delete', target, *devices]
    else:
        command = ['volume', 'destroy', target, *devices, '--json']
        if name != 'extra':
            command.append('--force')
    if cli is None:
        return command
    if args.clone and expected_error:
        reply = sp.run([cli, *command], text=True, capture_output=True, timeout=30)
        assert reply.returncode == 1 and not reply.stdout and expected_error in reply.stderr, reply
        return reply.stderr.strip()
    report = fixture.run(cli, *command, expected=1 if expected_error else 0)
    if args.clone:
        assert "source_snapshot='vol@retained'" in report and 'logically destroyed' in report, report
        handoff = re.search(r'candidates=(\d+) handed_off=(\d+) pending_objects=0 pending_plans=0 secure_erasure=false', report)
        assert handoff and handoff[1] == handoff[2] == '4' and 'handoff_error' not in report, report
        return report.strip()
    row = json.loads(report)
    if expected_error:
        assert not row['ok'] and expected_error in row['error'], row
        return row['error']
    assert row['ok'] and row['destroyed_entries'] == 1, row
    debt = row['reclaim']
    assert debt['candidate_objects'] >= 3 and debt['candidate_objects'] == debt['handed_off_objects'], debt
    assert debt['pending_objects'] == debt['pending_plans'] == 0 and debt['handoff_error'] is None, debt
    assert not debt['secure_erasure'], debt
    return debt


def run_case(args, phase, cut):
    cli, pool = args.cli, args.pool
    work = Path(tempfile.mkdtemp(prefix=phase+'-', dir=args.scratch))
    member = work / 'member'
    shutil.copyfile(args.source, member)
    loop = fixture.run('losetup', '--find', '--show', member).strip()
    try:
        fixture.run('udevadm', 'settle', '--timeout=10')
        devices = ['--devices', loop]
        destroy = delete(args, None, devices)
        missing = 'not found' if args.clone else 'does not exist'
        mismatch = 'not an unpromoted volume clone' if args.clone else 'has snapshots'
        if phase == 'control':
            before = clone.digest(member)
            report = delete(args, args.control, devices, expected_error='no space left on device')
            assert clone.volumes(args.control, pool, *devices) == ['extra', 'vol']
            clone.scrub(args.control, pool, *devices)
            assert clone.digest(member) == before
            print('CONTROL-EXACT', report, flush=True)
            return
        if phase == 'normal':
            for name, error in [('missing', missing), ('vol', mismatch)]:
                before = clone.digest(member)
                delete(args, cli, devices, name, expected_error=error)
                assert clone.digest(member) == before
            reopen(args, loop, work, 'original', present=True, read_only=True)
        else:
            p = sp.run([args.tracer, cli, args.arm, cut, phase, '--', cli, *destroy],
                       text=True, capture_output=True, timeout=60)
            assert p.returncode == 0 and not p.stdout and re.search(r'^CUT '+phase+r' ', p.stderr, re.M), p
            print(p.stderr.strip(), flush=True)
            present = phase == 'after-retirement'
            reopen(args, loop, work, 'cut-readonly', present=present, read_only=True)
            reopen(args, loop, work, 'cut-recover', present=present, read_only=False)
        if phase != 'after-publication':
            print('DESTROYED', delete(args, cli, devices), flush=True)
        before = clone.digest(member)
        delete(args, cli, devices, expected_error=missing)
        assert clone.digest(member) == before
        reopen(args, loop, work, 'finished', present=False, read_only=True)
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
    parser.add_argument('--clone', action='store_true', help='delete an unpromoted copy-on-write clone')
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
        cases += [('after-retirement', offset('tidefs_pool_runtime::PoolRuntime::publish_volume_release')),
                  ('after-publication', offset('tidefs_pool_runtime::PoolRuntime::finish_volume_reclaim'))]
    os.umask(0o077)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '9a' * 32
    fixture.run('mount', '-t', 'tmpfs', '-o', 'size=8m,mode=700', 'tmpfs', '/run/tidefs')
    try:
        for phase, cut in cases:
            run_case(args, phase, cut)
    finally:
        fixture.run('umount', '/run/tidefs')
    assert clone.digest(args.source) == original
    print('EXPORTED-CLONE-DELETE-PASS' if args.clone else 'EXPORTED-VOLUME-DESTROY-PASS')


if __name__ == '__main__':
    main()
