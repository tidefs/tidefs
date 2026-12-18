#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check exported clone creation, recovery and isolation at history exhaustion."""

import argparse
import hashlib
import importlib.util
import json
import mmap
import os
import re
import shutil
import subprocess as sp
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('offline-resize-repeat.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
PINNED = '449172d6ca9d7de41ae5002d1c862c1fcb77e4b60f92388e20656b4bb10fd5be'
NEW_PAGE = hashlib.shake_256(b'only the clone changed').digest(4096)


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def volumes(cli, pool, *args):
    report = json.loads(fixture.run(cli, 'volume', 'list', '--pool', pool, *args, '--json'))
    return sorted(row['path'] for row in report['items'])


def scrub(cli, pool, *args, good=True):
    report = json.loads(fixture.run(cli, 'snapshot', 'scrub', pool + '/vol@retained',
                                    *args, '--json', expected=0 if good else 1))
    assert report['pass'] is good, report
    if good:
        assert report['payloads'] == 640, report
    return report


@contextmanager
def attachment(cli, pool, name, log, *, size=fixture.LOW):
    target = f'{pool}/{name}'
    with log.open('xb') as f:
        child = sp.Popen([cli, 'block', 'attach', target], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)

    def lookup():
        status = sp.run([cli, 'pool', 'status', pool, '--json'], text=True, capture_output=True, timeout=10)
        report = json.loads(status.stdout)
        if status.returncode:
            assert report.get('kind') == 'owner_busy', status
            return None
        for row in report['block_attachments']:
            device = row.get('device')
            if row['volume'] == name and device and Path(device).is_block_device():
                return Path(device)
        return None

    try:
        disk = fixture.wait_for(child, log, lookup)
        assert int(fixture.run('blockdev', '--getsize64', disk)) == size
        yield disk
        fixture.run(cli, 'volume', 'detach', target)
        assert child.wait(timeout=20) == 0 and not disk.exists(), log.read_text()
    finally:
        fixture.stop(child)


def reopen(args, member, loop, work, case, *, present, read_only, change=False, changed=False):
    mnt, log = work / case, work / (case + '.log')
    mnt.mkdir()
    cli, pool = args.cli, args.pool
    before = digest(member) if read_only else None
    flags = ['--read-only'] if read_only else []
    if args.profile:
        flags += ['--coherency', args.profile]
    with log.open('xb') as f:
        owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', loop,
                          '--mountpoint', mnt, *flags], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    try:
        fixture.wait_for(owner, log, mnt.is_mount)
        assert volumes(cli, pool) == (['extra', 'vol'] if present else ['vol'])
        assert (mnt / 'guard').read_bytes() == b'keep through exported resize retirement'
        if present:
            with attachment(cli, pool, 'extra', work / (case + '-clone.log')) as disk:
                fixture.volume_image(disk, first_page=NEW_PAGE if changed else None)
                if change:
                    fixture.overwrite_first_block(disk, NEW_PAGE)
        with attachment(cli, pool, 'vol', work / (case + '-source.log')) as disk:
            fixture.volume_image(disk)
        scrub(cli, pool)
        fixture.run(cli, 'pool', 'export', pool)
        assert owner.wait(timeout=20) == 0, log.read_text()
    finally:
        fixture.stop(owner)
        if mnt.is_mount():
            fixture.run('umount', '-l', mnt)
    if read_only:
        assert digest(member) == before


def damaged_refusal(args, member, loop, create):
    cli, pool = args.cli, args.pool
    needle = hashlib.shake_256(b'0').digest(4096)
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        pos = media.find(needle)
        assert pos >= 0 and media.find(needle, pos + 1) == -1, pos
    before = digest(member)
    at, byte = pos + 611, needle[611:612]
    with open(loop, 'r+b', buffering=0) as f:
        assert os.pread(f.fileno(), 1, at) == byte
        assert os.pwrite(f.fileno(), bytes([byte[0] ^ 128]), at) == 1
        os.fsync(f.fileno())
        try:
            bad = digest(member)
            failure = scrub(cli, pool, '--devices', loop, good=False)
            p = sp.run([cli, *create], text=True, capture_output=True, timeout=30)
            assert p.returncode == 1 and not p.stdout and failure['scan_error'] in p.stderr, p
            assert volumes(cli, pool, '--devices', loop) == ['vol']
            assert digest(member) == bad
            print('DAMAGED-SOURCE-REFUSED-UNCHANGED', p.stderr.strip(), flush=True)
        finally:
            assert os.pwrite(f.fileno(), byte, at) == 1
            os.fsync(f.fileno())
    assert digest(member) == before
    scrub(cli, pool, '--devices', loop)


def run_case(args, phase, cut):
    cli, pool = args.cli, args.pool
    work = Path(tempfile.mkdtemp(prefix=phase+'-', dir=args.scratch))
    member = work / 'member'
    shutil.copyfile(args.source, member)
    loop = fixture.run('losetup', '--find', '--show', member).strip()
    try:
        fixture.run('udevadm', 'settle', '--timeout=10')
        devices = ['--devices', loop]
        create = ['snapshot', 'clone', 'create', pool + '/extra', pool + '/vol@retained', *devices]
        if phase == 'control':
            p = sp.run([args.control, *create], text=True, capture_output=True, timeout=30)
            assert p.returncode == 1 and not p.stdout and 'no space left on device' in p.stderr, p
            assert volumes(args.control, pool, *devices) == ['vol']
            scrub(args.control, pool, *devices)
            print('CONTROL-EXACT', p.stderr.strip(), flush=True)
            return
        if phase == 'normal':
            before = digest(member)
            invalid = [*create]
            invalid[4] = pool + '/vol@missing'
            p = sp.run([cli, *invalid], text=True, capture_output=True, timeout=30)
            assert p.returncode == 1 and not p.stdout and 'not found' in p.stderr, p
            assert digest(member) == before
            if not args.profile:
                damaged_refusal(args, member, loop, create)
        else:
            p = sp.run([args.tracer, cli, args.arm, cut, phase, '--', cli, *create],
                       text=True, capture_output=True, timeout=60)
            assert p.returncode == 0 and not p.stdout and re.search(r'^CUT '+phase+r' ', p.stderr, re.M), p
            print(p.stderr.strip(), flush=True)
            present = phase == 'after-publication'
            reopen(args, member, loop, work, 'cut-readonly', present=present, read_only=True)
            reopen(args, member, loop, work, 'cut-recover', present=present, read_only=False)
        if phase != 'after-publication':
            report = fixture.run(cli, *create)
            assert "source_snapshot='vol@retained'" in report and 'created' in report, report
            print('CREATED', report.strip(), flush=True)
        before = digest(member)
        p = sp.run([cli, *create], text=True, capture_output=True, timeout=30)
        assert p.returncode == 1 and not p.stdout and 'already exists' in p.stderr, p
        assert digest(member) == before
        reopen(args, member, loop, work, 'clone-readonly', present=True, read_only=True)
        reopen(args, member, loop, work, 'clone-write', present=True, read_only=False, change=True)
        reopen(args, member, loop, work, 'changed-readonly', present=True, read_only=True, changed=True)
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
    original = digest(args.source)
    args.pool = 'offresize' + args.source.parent.name.rsplit('.', 1)[-1].lower()
    cases = [('control', None), ('normal', None)]
    if not args.profile:
        assert original == PINNED and args.pool == 'offresize59dszjdp'
        sym = fixture.run('nm', '-an', '--demangle', args.cli)

        def offset(symbol):
            matches = re.findall(r'^([0-9a-f]+) [tT] ' + re.escape(symbol) + r'$', sym, re.M)
            assert len(matches) == 1, (symbol, matches)
            return matches[0]

        args.arm = offset('tidefs_pool_runtime::volume_retirement::retire_exported_named_history_overflow')
        cases += [('after-retirement', offset('tidefs_pool_runtime::PoolRuntime::publish_volume_clone')),
                  ('after-publication', offset('tidefs_pool_import::PoolImportOwner::export_offline'))]
    os.umask(0o077)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '9a' * 32
    fixture.run('mount', '-t', 'tmpfs', '-o', 'size=8m,mode=700', 'tmpfs', '/run/tidefs')
    try:
        for phase, cut in cases:
            run_case(args, phase, cut)
    finally:
        fixture.run('umount', '/run/tidefs')
    assert digest(args.source) == original
    print('EXPORTED-CLONE-CREATE-PASS')


if __name__ == '__main__':
    main()
