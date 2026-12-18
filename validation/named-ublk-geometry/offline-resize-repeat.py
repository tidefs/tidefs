#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise administrative turnover and verify a fresh raw attachment."""

import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import subprocess as sp
import tempfile
import time
from contextlib import ExitStack, contextmanager


LOW = 256 << 20
HIGH = LOW + 4096
DATA = 40 << 20
TRANSFER = 128 << 10


def run(*args, expected=0):
    p = sp.run(args, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p.stdout


def wait_for(child, log, check):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        assert child.poll() is None, log.read_text()
        if result := check():
            return result
        time.sleep(.025)
    raise AssertionError(log.read_text())


def stop(child):
    if child.poll() is None:
        child.kill()
        child.wait(timeout=15)


def volume_image(disk, *, write=False, first_page=None, size=LOW, data=DATA):
    fd = os.open(disk, (os.O_RDWR if write else os.O_RDONLY) | os.O_DIRECT)
    try:
        with mmap.mmap(-1, TRANSFER) as buf:
            limit = data if write else size
            for offset in range(0, limit, TRANSFER):
                content = hashlib.shake_256(str(offset).encode()).digest(TRANSFER)
                if offset >= data:
                    content = bytes(TRANSFER)
                if offset == 0 and first_page is not None:
                    assert not write and len(first_page) == 4096
                    content = first_page + content[4096:]
                if write:
                    buf[:] = content
                    assert os.pwrite(fd, buf, offset) == TRANSFER
                    if offset % (1 << 20) == 0:
                        os.fsync(fd)
                else:
                    assert os.preadv(fd, [buf], offset) == TRANSFER
                    assert buf[:] == content, offset
            if write:
                os.fsync(fd)
            elif int(run('blockdev', '--getsize64', disk)) == size + 4096:
                assert os.preadv(fd, [memoryview(buf)[:4096]], size) == 4096
                assert not any(buf[:4096])
    finally:
        os.close(fd)


def check_empty_volume(disk, size):
    assert int(run('blockdev', '--getsize64', disk)) == size
    with disk.open('rb', buffering=0) as f:
        empty = bytes(TRANSFER)
        for offset in range(0, size, TRANSFER):
            assert f.read(TRANSFER) == empty[:min(TRANSFER, size - offset)], offset
        assert f.read(1) == b''


def overwrite_first_block(disk, content):
    fd = os.open(disk, os.O_RDWR | os.O_DIRECT)
    try:
        with mmap.mmap(-1, 4096) as page:
            page[:] = content
            assert os.pwrite(fd, page, 0) == len(page)
            os.fsync(fd)
    finally:
        os.close(fd)


def rotate_snapshots(cli, target, snapshot, rounds, devices=()):
    rotating = target + '@rotate'
    for step in range(rounds):
        if step % 128 == 0:
            refusal = sp.run([cli, 'snapshot', 'create', snapshot, *devices],
                             text=True, capture_output=True, timeout=30)
            assert refusal.returncode == 1 and 'already exists' in refusal.stderr, refusal
        for verb in ('create', 'destroy'):
            p = sp.run([cli, 'snapshot', verb, rotating, *devices], text=True,
                       capture_output=True, timeout=30)
            if p.returncode:
                failure = (step + 1, verb, p.stdout, p.stderr)
                print('stopped', failure, flush=True)
                return failure
        if (step + 1) % 128 == 0:
            print('snapshot cycles', step + 1, flush=True)
    return None


@contextmanager
def scratch_member(member, size):
    with member.open('xb') as f:
        f.truncate(size)
    loop = run('losetup', '--find', '--show', member).strip()
    try:
        run('udevadm', 'settle', '--timeout=10')
        assert run('losetup', '-n', '-O', 'BACK-FILE', loop).strip() == str(member)
        yield loop
    finally:
        assert run('losetup', '-n', '-O', 'BACK-FILE', loop).strip() == str(member)
        run('losetup', '-d', loop)
        assert not run('losetup', '-j', member).strip()


def case(candidate, control, work, profile, precondition, rounds, mode, mirror):
    members = [work / name for name in ('member', 'mate')[:2 if mirror else 1]]
    member_size = (16 if mode in ('mounted-rollback', 'mounted-clones', 'mounted-rename', 'mounted-volumes') else 64) << 20
    with ExitStack() as cleanup:
        loops = [cleanup.enter_context(scratch_member(member, member_size)) for member in members]
        keep = exercise(candidate, control, work, profile, precondition, rounds, mode, members, loops)
    if not keep:
        for member in members:
            member.unlink()


def exercise(candidate, control, work, profile, precondition, rounds, mode, members, loops):
    pool = 'offresize' + work.name.rsplit('.', 1)[-1].lower()
    target = f'{pool}/vol'
    snapshot = target + '@retained'
    release = target + '@release'
    extra = f'{pool}/extra'
    extra_size = (3 << 20) + 4096
    guard_bytes = b'keep through exported resize retirement'
    prepare_destroy = mode == 'prepare-exported-volume-destroy'
    prepare_clone = mode == 'prepare-exported-clone-delete'
    if prepare_destroy:
        extra_size = 8 << 20

    def ctl(cli, *args, **kw):
        return run(cli, *args, **kw)

    def digest():
        def digest_member(member):
            with member.open('rb') as f:
                return hashlib.file_digest(f, 'sha256').hexdigest()
        return tuple(digest_member(member) for member in members)

    def status(cli):
        for _ in range(80):
            p = sp.run([cli, 'pool', 'status', pool, '--json'], text=True,
                       capture_output=True, timeout=10)
            report = json.loads(p.stdout)
            if p.returncode == 0:
                return report
            assert report.get('kind') == 'owner_busy' and report.get('retryable'), report
            time.sleep(.025)
        raise AssertionError('live status remained busy')

    @contextmanager
    def owner(cli, label, *, read_only=False):
        mnt = work / label
        mnt.mkdir()
        log = work / (label + '.log')
        flags = ['--read-only'] if read_only else []
        with log.open('xb') as out:
            child = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--devices', *loops,
                              '--mountpoint', mnt, '--coherency', profile, *flags],
                             stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        try:
            wait_for(child, log, mnt.is_mount)
            yield mnt
            if prepare_clone:
                run('udevadm', 'settle', '--timeout=10')
            ctl(cli, 'pool', 'export', pool)
            assert child.wait(timeout=20) == 0, log.read_text()
        finally:
            stop(child)
            if sp.run(['findmnt', '-rn', '-M', mnt], stdout=sp.DEVNULL).returncode == 0:
                run('umount', '-l', mnt)

    @contextmanager
    def attach(cli, label, volume=target):
        log = work / ('attach-' + label + '.log')
        with log.open('xb') as out:
            child = sp.Popen([cli, 'block', 'attach', volume], stdin=sp.DEVNULL,
                             stdout=out, stderr=sp.STDOUT)

        def find_disk():
            for row in status(cli)['block_attachments']:
                if row['volume'] == volume.split('/', 1)[1] and row.get('device'):
                    disk = Path(row['device'])
                    if disk.is_block_device():
                        return disk
            return None

        try:
            disk = wait_for(child, log, find_disk)
            yield disk
            ctl(cli, 'volume', 'detach', volume)
            assert child.wait(timeout=20) == 0 and not disk.exists(), log.read_text()
        finally:
            stop(child)

    if mode == 'mounted-rollback':
        rollback_turnover(candidate, pool, target, loops, owner, attach, digest, rounds)
        return False

    if mode == 'mounted-clones':
        clone_turnover(candidate, pool, target, loops, owner, attach, digest, rounds)
        return False

    if mode == 'mounted-volumes':
        volume_turnover(candidate, pool, target, loops, owner, attach, digest, rounds)
        return False

    if mode == 'mounted-rename':
        rename_turnover(candidate, pool, target, loops, owner, attach, digest, rounds)
        return False

    redundancy = ('--redundancy', 'replicated=2') if len(loops) == 2 else ()
    ctl(control, 'pool', 'create', pool, '--no-mount', '--zero', *redundancy, '--devices', *loops)
    ctl(control, 'volume', 'create', target, '--size', str(LOW), '--devices', *loops)
    if prepare_destroy:
        ctl(control, 'volume', 'create', extra, '--size', str(extra_size), '--devices', *loops)
    last = LOW
    warm_cli = candidate if mode == 'mounted' else control
    with owner(warm_cli, 'warm') as mounted:
        guard = mounted / 'guard'
        with guard.open('xb') as f:
            f.write(guard_bytes)
            f.flush()
            os.fsync(f.fileno())
        directory = os.open(mounted, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        with attach(warm_cli, 'warm') as disk:
            volume_image(disk, write=True)
        if prepare_destroy:
            with attach(warm_cli, 'extra', extra) as disk:
                overwrite_first_block(disk, hashlib.shake_256(b'doomed volume exact bytes').digest(4096))
        ctl(warm_cli, 'snapshot', 'create', snapshot)
        if prepare_clone:
            ctl(warm_cli, 'snapshot', 'clone', 'create', extra, snapshot)
            with attach(warm_cli, 'clone-first-page', extra) as disk:
                overwrite_first_block(disk, hashlib.shake_256(b'only the clone changed').digest(4096))
        if mode == 'mounted':
            failure = rotate_snapshots(warm_cli, target, snapshot, rounds)
        elif mode in ('exported', 'exported-destroy', 'exported-volume-create',
                      'prepare-exported-history', 'prepare-exported-volume-destroy',
                      'prepare-exported-clone-delete'):
            if mode == 'exported-destroy':
                with attach(warm_cli, 'release') as disk:
                    overwrite_first_block(disk, b'R' * 4096)
                ctl(warm_cli, 'snapshot', 'create', release)
                with attach(warm_cli, 'restore') as disk:
                    overwrite_first_block(disk, hashlib.shake_256(b'0').digest(4096))
            exhausted = rotate_snapshots(control, target, snapshot, precondition)
            assert exhausted is not None, 'control did not exhaust named history'
            _, verb, _, stderr = exhausted
            assert (verb == 'create' or prepare_clone) and 'no space left on device' in stderr, exhausted
        for step in range(0 if mode else precondition):
            size = HIGH if step % 2 == 0 else LOW
            report = json.loads(ctl(control, 'volume', 'resize', target,
                                    '--size', str(size), '--json'))
            assert report['ok'] and report['size'] == size, report
            last = size
            if (step + 1) % 1000 == 0:
                print('precondition', step + 1, flush=True)
    print('exported', last, *digest(), flush=True)

    if mode in ('prepare-exported-history', 'prepare-exported-volume-destroy', 'prepare-exported-clone-delete'):
        return True  # Preserve the exported member but release the loop.

    if mode == 'exported-volume-create':
        devices = ('--devices', *loops)
        before = digest()
        for path, size, reason in (
            (extra, 4097, 'aligned to 4096'),
            (target, extra_size, 'already exists'),
            (f'{pool}/absent/extra', extra_size, 'does not exist'),
            (f'{target}/extra', extra_size, 'not a filesystem'),
        ):
            refusal = sp.run([candidate, 'volume', 'create', path, '--size', str(size), *devices, '--json'],
                             text=True, capture_output=True, timeout=30)
            assert refusal.returncode == 1, refusal
            report = json.loads(refusal.stdout)
            assert not report['ok'] and reason in report['error'], report
            assert digest() == before, f'invalid exported create changed the member: {reason}'
        result = sp.run([candidate, 'volume', 'create', extra, '--size', str(extra_size), *devices, '--json'],
                        text=True, capture_output=True, timeout=60)
        failure = None if result.returncode == 0 else result
        report = json.loads(result.stdout)
        print('exported volume create', report, flush=True)
        if failure is None:
            assert report['ok'] and report['size'] == extra_size and report['block_size'] == 4096, report
            assert report['name'] == 'extra' and report['id'], report
    elif mode == 'exported-destroy':
        devices = ('--devices', *loops)
        before = digest()
        refusal = sp.run([candidate, 'snapshot', 'destroy', target + '@missing', *devices],
                         text=True, capture_output=True, timeout=30)
        assert refusal.returncode == 1 and 'dataset not found in catalog' in refusal.stderr, refusal
        assert digest() == before, 'invalid exported snapshot deletion changed the member'
        report = json.loads(ctl(candidate, 'snapshot', 'scrub', release, '--json', *devices))
        assert report['pass'] and report['payloads'] > 0, report
        result = sp.run([candidate, 'snapshot', 'destroy', release, *devices],
                        text=True, capture_output=True, timeout=60)
        failure = None if result.returncode == 0 else result
        print('exported destroy', result.stdout, result.stderr, flush=True)
        if failure is None:
            assert 'logically destroyed' in result.stdout, result
            receipt = result.stdout.split(' candidates=', 1)[1].split()[0]
            assert int(receipt) > 0, result
    elif mode == 'exported':
        devices = ('--devices', *loops)
        before = digest()
        refusal = sp.run([candidate, 'snapshot', 'create', snapshot, *devices],
                         text=True, capture_output=True, timeout=30)
        assert refusal.returncode == 1 and 'already exists' in refusal.stderr, refusal
        assert digest() == before, 'invalid exported snapshot creation changed the member'
        failure = rotate_snapshots(candidate, target, snapshot, rounds, devices)
    elif not mode:
        before = digest()
        refused = sp.run([candidate, 'volume', 'resize', target, '--size', str(last),
                          '--devices', *loops, '--json'], text=True, capture_output=True, timeout=30)
        assert refused.returncode == 1, refused
        report = json.loads(refused.stdout)
        assert not report['ok'] and 'already matches' in report['error'], report
        assert digest() == before, 'invalid resize changed the member'

        failure = None
        started = time.monotonic()
        for step in range(rounds):
            size = HIGH if last == LOW else LOW
            p = sp.run([candidate, 'volume', 'resize', target, '--size', str(size),
                        '--devices', *loops, '--json'], text=True, capture_output=True, timeout=60)
            if p.returncode != 0:
                failure = (step, p.stdout, p.stderr)
                print('stopped', failure, flush=True)
                break
            report = json.loads(p.stdout)
            assert report['ok'] and report['size'] == size, report
            last = size
            if (step + 1) % 128 == 0:
                print('offline', step + 1, round(time.monotonic() - started, 2), flush=True)

    before = digest()
    with owner(candidate, 'cold', read_only=True) as mounted:
        with attach(candidate, 'cold') as disk:
            assert int(run('blockdev', '--getsize64', disk)) == last
            volume_image(disk)
        if mode == 'exported-volume-create':
            report = json.loads(ctl(candidate, 'volume', 'list', '--pool', pool, '--json'))
            names = ['extra', 'vol'] if failure is None else ['vol']
            assert sorted(row['path'] for row in report['items']) == names, report
            if failure is None:
                with attach(candidate, 'extra', extra) as disk:
                    check_empty_volume(disk, extra_size)
        assert (mounted / 'guard').read_bytes() == guard_bytes
        if mode:
            inventory = json.loads(ctl(candidate, 'snapshot', 'list', pool, '--json'))
            expected = ['vol@retained']
            if mode == 'exported-destroy' and failure is not None:
                expected.append('vol@release')
            if mode == 'mounted' and failure is not None and failure[1] == 'destroy':
                expected.append('vol@rotate')
            assert sorted(row['path'] for row in inventory['volume_snapshots']) == sorted(expected), inventory
        report = json.loads(ctl(candidate, 'snapshot', 'scrub', snapshot, '--json'))
        assert report['pass'] and report['payloads'] > 0, report
    assert digest() == before, 'read-only reopen changed the member'
    print('COLD-EXACT', last, *before, flush=True)
    assert failure is None, failure
    return False


def rollback_turnover(cli, pool, target, loops, owner, attach, digest, rounds):
    size = 16 << 20
    data = 1 << 20
    guard = b'keep FUSE guard through volume rollback'
    changed = hashlib.shake_256(b'second retained image differs here').digest(4096)
    snapshots = ('vol@first', 'vol@second')
    run(cli, 'pool', 'create', pool, '--no-mount', '--zero', '--redundancy',
        'replicated=2', '--devices', *loops)
    run(cli, 'volume', 'create', target, '--size', str(size), '--devices', *loops)

    def inventory():
        report = json.loads(run(cli, 'snapshot', 'list', pool, '--json'))
        rows = report['volume_snapshots']
        assert sorted(row['path'] for row in rows) == list(snapshots), rows
        return {row['path']: row for row in rows}

    def verify_image(disk, selected):
        assert int(run('blockdev', '--getsize64', disk)) == size
        volume_image(disk, size=size, data=data, first_page=changed if selected else None)

    selected, generation, failure = 1, 0, None
    with owner(cli, 'warm') as mounted:
        with (mounted / 'guard').open('xb') as f:
            f.write(guard)
            f.flush()
            os.fsync(f.fileno())
        directory = os.open(mounted, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        with attach(cli, 'seed') as disk:
            volume_image(disk, write=True, size=size, data=data)
        run(cli, 'snapshot', 'create', f'{pool}/{snapshots[0]}')
        with attach(cli, 'modify') as disk:
            overwrite_first_block(disk, changed)
        run(cli, 'snapshot', 'create', f'{pool}/{snapshots[1]}')
        retained = inventory()
        assert retained[snapshots[0]]['id'] != retained[snapshots[1]]['id']
        with attach(cli, 'busy-refusal') as disk:
            refusal = sp.run([cli, 'snapshot', 'rollback', f'{pool}/{snapshots[0]}'],
                             text=True, capture_output=True, timeout=30)
            assert refusal.returncode and not refusal.stdout and 'export' in refusal.stderr.lower(), refusal
            verify_image(disk, selected)
        for step in range(1, rounds + 1):
            tag = snapshots[1 - selected]
            reply = sp.run([cli, 'snapshot', 'rollback', f'{pool}/{tag}', '--units', 'raw'],
                           text=True, capture_output=True, timeout=30)
            if reply.returncode:
                failure = (step, reply.stdout, reply.stderr)
                print('stopped', failure, flush=True)
                break
            assert reply.stdout.startswith(f"volume snapshot '{tag}' restored to 'vol' (size={size} "), reply
            actual = re.search(r' generation=(\d+)', reply.stdout)
            assert actual and int(actual[1]) > generation, reply
            selected, generation = 1 - selected, int(actual[1])
            if step <= 2 or step % 512 == 0:
                with attach(cli, f'live-{step}') as disk:
                    verify_image(disk, selected)
                print('ROLLBACK-SWITCHES', step, 'selected', selected, 'generation', generation, flush=True)

    before = digest()
    with owner(cli, 'cold', read_only=True) as mounted:
        with attach(cli, 'cold') as disk:
            verify_image(disk, selected)
        assert (mounted / 'guard').read_bytes() == guard
        assert inventory() == retained
        for tag in snapshots:
            report = json.loads(run(cli, 'snapshot', 'scrub', f'{pool}/{tag}', '--json'))
            assert report['pass'] and report['payloads'] > 0, report
    assert digest() == before, 'read-only reopen changed either member'
    print('COLD-EXACT', selected, *before, flush=True)
    assert failure is None, failure


def clone_turnover(cli, pool, target, loops, owner, attach, digest, rounds):
    size = 16 << 20
    data = 1 << 20
    guard = b'keep FUSE guard through clone turnover'
    clone = f'{pool}/copy'
    snapshot = target + '@retained'
    changed = hashlib.shake_256(b'write to the isolated volume clone').digest(4096)
    run(cli, 'pool', 'create', pool, '--no-mount', '--zero', '--redundancy',
        'replicated=2', '--devices', *loops)
    run(cli, 'volume', 'create', target, '--size', str(size), '--devices', *loops)

    def inventory():
        report = json.loads(run(cli, 'snapshot', 'list', pool, '--json'))
        rows = report['volume_snapshots']
        assert len(rows) == 1 and rows[0]['path'] == 'vol@retained', rows
        return rows[0]

    def verify_image(disk, page=None):
        assert int(run('blockdev', '--getsize64', disk)) == size
        volume_image(disk, size=size, data=data, first_page=page)

    lineage = "volume clone 'copy' source_snapshot='vol@retained' source_volume='vol' kind=volume promoted=false"
    failure = None
    still_cloned = False
    with owner(cli, 'warm') as mounted:
        with (mounted / 'guard').open('xb') as f:
            f.write(guard)
            f.flush()
            os.fsync(f.fileno())
        directory = os.open(mounted, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        with attach(cli, 'seed') as disk:
            volume_image(disk, write=True, size=size, data=data)
        run(cli, 'snapshot', 'create', snapshot)
        retained = inventory()
        for step in range(1, rounds + 1):
            args = [cli, 'snapshot', 'clone']
            made = sp.run([*args, 'create', clone, snapshot], text=True, capture_output=True, timeout=30)
            if made.returncode:
                failure = (step, 'create', made.stdout, made.stderr)
                break
            assert lineage in made.stdout, made
            still_cloned = True
            if step == 1:
                duplicate = sp.run([*args, 'create', clone, snapshot],
                                   text=True, capture_output=True, timeout=30)
                assert duplicate.returncode and 'already exists' in duplicate.stderr, duplicate
            if step == 1 or step % 512 == 0:
                with attach(cli, f'clone-{step}', clone) as disk:
                    verify_image(disk)
                    if step == 1:
                        busy = sp.run([*args, 'delete', clone], text=True, capture_output=True, timeout=30)
                        assert busy.returncode and 'export' in busy.stderr.lower(), busy
                        overwrite_first_block(disk, changed)
                        verify_image(disk, changed)
                with attach(cli, f'source-{step}') as disk:
                    verify_image(disk)
            gone = sp.run([*args, 'delete', clone], text=True, capture_output=True, timeout=30)
            if gone.returncode:
                failure = (step, 'delete', gone.stdout, gone.stderr)
                break
            assert lineage in gone.stdout and 'logically destroyed' in gone.stdout, gone
            still_cloned = False
            if step <= 2 or step % 512 == 0:
                print('CLONE-TURNS', step, flush=True)
        if failure is not None:
            print('stopped', failure, flush=True)

    before = digest()
    with owner(cli, 'cold', read_only=True) as mounted:
        with attach(cli, 'cold') as disk:
            verify_image(disk)
        expected = ['copy', 'vol'] if still_cloned else ['vol']
        rows = json.loads(run(cli, 'volume', 'list', '--pool', pool, '--json'))['items']
        assert sorted(row['path'] for row in rows) == expected, rows
        if still_cloned:
            with attach(cli, 'cold-clone', clone) as disk:
                verify_image(disk, changed if failure[0] == 1 else None)
        assert (mounted / 'guard').read_bytes() == guard
        assert inventory() == retained
        report = json.loads(run(cli, 'snapshot', 'scrub', snapshot, '--json'))
        assert report['pass'] and report['payloads'] > 0, report
    assert digest() == before, 'read-only reopen changed either member'
    print('COLD-EXACT', *before, flush=True)
    assert failure is None, failure


def rename_turnover(cli, pool, target, loops, owner, attach, digest, rounds):
    size = 16 << 20
    data = 1 << 20
    guard = b'keep FUSE guard through volume rename'
    names = ('vol', 'parent/moved')
    redundancy = ('--redundancy', 'replicated=2') if len(loops) == 2 else ()
    run(cli, 'pool', 'create', pool, '--no-mount', '--zero', *redundancy, '--devices', *loops)
    run(cli, 'volume', 'create', target, '--size', str(size), '--devices', *loops)

    def inventory(path):
        rows = json.loads(run(cli, 'snapshot', 'list', pool, '--json'))['volume_snapshots']
        assert len(rows) == 1 and rows[0]['path'] == path + '@retained', rows
        return {key: value for key, value in rows[0].items() if key not in ('path', 'source')}

    def rename(current, dest):
        return sp.run([cli, 'volume', 'rename', f'{pool}/{current}', f'{pool}/{dest}'],
                      text=True, capture_output=True, timeout=30)

    def verify_image(disk):
        assert int(run('blockdev', '--getsize64', disk)) == size
        volume_image(disk, size=size, data=data)

    index, failure = 0, None
    with owner(cli, 'warm') as mounted:
        run(cli, 'filesystem', 'create', f'{pool}/parent')
        with (mounted / 'guard').open('xb') as f:
            f.write(guard)
            f.flush()
            os.fsync(f.fileno())
        directory = os.open(mounted, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        with attach(cli, 'seed') as disk:
            volume_image(disk, write=True, size=size, data=data)
            refused = rename('vol', 'parent/moved')
            assert refused.returncode and not refused.stdout and 'export' in refused.stderr.lower(), refused
            verify_image(disk)
        run(cli, 'snapshot', 'create', target + '@retained')
        retained = inventory(names[index])
        invalid = rename('vol', 'missing/moved')
        assert invalid.returncode and not invalid.stdout and 'parent' in invalid.stderr.lower(), invalid
        for step in range(1, rounds + 1):
            current, dest = names[index], names[1 - index]
            reply = rename(current, dest)
            if reply.returncode:
                failure = (step, current, dest, reply.stdout, reply.stderr)
                print('stopped', failure, flush=True)
                break
            assert f"'{current}' renamed to '{dest}'" in reply.stdout, reply
            index = 1 - index
            if step <= 2 or step % 512 == 0:
                assert inventory(dest) == retained
                print('RENAME-TURNS', step, dest, flush=True)

    before = digest()
    name = names[index]
    with owner(cli, 'cold', read_only=True) as mounted:
        rows = json.loads(run(cli, 'volume', 'list', '--pool', pool, '--json'))['items']
        assert [row['path'] for row in rows] == [name], rows
        with attach(cli, 'cold', f'{pool}/{name}') as disk:
            verify_image(disk)
        assert (mounted / 'guard').read_bytes() == guard
        assert inventory(name) == retained
        report = json.loads(run(cli, 'snapshot', 'scrub', f'{pool}/{name}@retained', '--json'))
        assert report['pass'] and report['payloads'] > 0, report
    assert digest() == before, 'read-only reopen changed a member'
    print('COLD-EXACT', name, *before, flush=True)
    assert failure is None, failure


def volume_turnover(cli, pool, target, loops, owner, attach, digest, rounds):
    size = 16 << 20
    data = 1 << 20
    guard = b'keep FUSE guard through ordinary volume turnover'
    snapshot = target + '@retained'
    extra = f'{pool}/temporary'
    redundancy = ('--redundancy', 'replicated=2') if len(loops) == 2 else ()
    run(cli, 'pool', 'create', pool, '--no-mount', '--zero', *redundancy, '--devices', *loops)
    run(cli, 'volume', 'create', target, '--size', str(size), '--devices', *loops)

    def inventory():
        rows = json.loads(run(cli, 'snapshot', 'list', pool, '--json'))['volume_snapshots']
        assert [row['path'] for row in rows] == ['vol@retained'], rows
        return rows

    def volume_names():
        return sorted(row['path'] for row in json.loads(
            run(cli, 'volume', 'list', '--pool', pool, '--json'))['items'])

    present, failure = False, None
    seeded = hashlib.shake_256(b'ordinary volume turnover temporary bytes').digest(4096)
    with owner(cli, 'warm') as mounted:
        with (mounted / 'guard').open('xb') as f:
            f.write(guard)
            f.flush()
            os.fsync(f.fileno())
        directory = os.open(mounted, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        with attach(cli, 'seed') as disk:
            volume_image(disk, write=True, size=size, data=data)
        run(cli, 'snapshot', 'create', snapshot)
        retained = inventory()
        for step in range(1, rounds + 1):
            created = sp.run([cli, 'volume', 'create', extra, '--size', str(size)],
                             text=True, capture_output=True, timeout=30)
            if created.returncode:
                failure = (step, 'create', created.stdout, created.stderr)
                break
            present = True
            if step == 1:
                with attach(cli, 'temporary-busy', extra) as disk:
                    assert int(run('blockdev', '--getsize64', disk)) == size
                    overwrite_first_block(disk, seeded)
                    refused = sp.run([cli, 'volume', 'destroy', extra], text=True,
                                     capture_output=True, timeout=30)
                    assert refused.returncode and not refused.stdout and 'export' in refused.stderr.lower(), refused
            destroyed = sp.run([cli, 'volume', 'destroy', extra], text=True,
                               capture_output=True, timeout=30)
            if destroyed.returncode:
                failure = (step, 'destroy', destroyed.stdout, destroyed.stderr)
                break
            present = False
            if step <= 2 or step % 512 == 0:
                assert volume_names() == ['vol']
                assert inventory() == retained
                print('VOLUME-TURNS', step, flush=True)
        if failure is not None:
            print('stopped', failure, flush=True)

    before = digest()
    with owner(cli, 'cold', read_only=True) as mounted:
        assert volume_names() == (['temporary', 'vol'] if present else ['vol'])
        with attach(cli, 'cold') as disk:
            volume_image(disk, size=size, data=data)
        if present:
            with attach(cli, 'cold-temporary', extra) as disk, open(disk, 'rb', buffering=0) as f:
                head = seeded if failure[0] == 1 else b'\0' * 4096
                assert f.read(4096) == head
        assert (mounted / 'guard').read_bytes() == guard
        assert inventory() == retained
        report = json.loads(run(cli, 'snapshot', 'scrub', snapshot, '--json'))
        assert report['pass'] and report['payloads'] > 0, report
    assert digest() == before, 'read-only reopen changed a member'
    print('COLD-EXACT', present, *before, flush=True)
    assert failure is None, failure


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('control', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('profile', choices=('strict', 'writeback'))
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--mounted-snapshots', dest='mode',
                           action='store_const', const='mounted')
    modes.add_argument('--mounted-volumes', dest='mode',
                       action='store_const', const='mounted-volumes')
    modes.add_argument('--mounted-rename', dest='mode',
                       action='store_const', const='mounted-rename')
    modes.add_argument('--mounted-clones', dest='mode',
                       action='store_const', const='mounted-clones')
    modes.add_argument('--mounted-rollback', dest='mode',
                       action='store_const', const='mounted-rollback')
    modes.add_argument('--exported-snapshots', dest='mode',
                           action='store_const', const='exported')
    modes.add_argument('--exported-snapshot-destroy', dest='mode',
                           action='store_const', const='exported-destroy')
    modes.add_argument('--exported-volume-create', dest='mode',
                           action='store_const', const='exported-volume-create')
    modes.add_argument('--prepare-exported-history', dest='mode',
                       action='store_const', const='prepare-exported-history')
    modes.add_argument('--prepare-exported-volume-destroy', dest='mode',
                       action='store_const', const='prepare-exported-volume-destroy')
    modes.add_argument('--prepare-exported-clone-delete', dest='mode',
                       action='store_const', const='prepare-exported-clone-delete')
    parser.add_argument('--mirror', action='store_true')
    parser.add_argument('--precondition', type=int, default=9000)
    parser.add_argument('--rounds', type=int, default=1024)
    args = parser.parse_args()
    if args.mode in ('mounted-rollback', 'mounted-clones'):
        args.mirror = True
    if args.mirror and args.mode not in ('mounted', 'mounted-rollback', 'mounted-clones', 'mounted-rename', 'mounted-volumes'):
        parser.error('--mirror is only available for mounted administration tests')
    if not __debug__ or args.rounds < 1:
        parser.error('run without -O and with at least one round')
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert Path('/dev/ublk-control').is_char_device() and Path('/dev/fuse').is_char_device()
    os.umask(0o077)
    os.environ['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '9a' * 32
    work = Path(tempfile.mkdtemp(prefix='offline-resize.', dir=args.scratch.resolve(strict=True)))
    print('case', work, flush=True)
    run('mount', '-t', 'tmpfs', '-o', 'size=8m,mode=700', 'tmpfs', '/run/tidefs')
    try:
        case(args.candidate.resolve(strict=True), args.control.resolve(strict=True), work,
             args.profile, args.precondition, args.rounds, args.mode, args.mirror)
    finally:
        run('umount', '/run/tidefs')
    if args.mode in ('prepare-exported-history', 'prepare-exported-volume-destroy', 'prepare-exported-clone-delete'):
        print('EXPORTED-HISTORY-READY', work / 'member', flush=True)
    elif args.mode == 'exported-volume-create':
        print('EXPORTED-VOLUME-CREATE-PASS', flush=True)
    elif args.mode == 'mounted-volumes':
        print('MOUNTED-VOLUME-PASS', flush=True)
    elif args.mode == 'mounted-rename':
        print('MOUNTED-RENAME-PASS', flush=True)
    elif args.mode == 'mounted-rollback':
        print('MOUNTED-ROLLBACK-PASS', flush=True)
    elif args.mode == 'mounted-clones':
        print('MOUNTED-CLONE-PASS', flush=True)
    else:
        print(f'{args.mode.upper()}-SNAPSHOT-PASS' if args.mode
              else 'OFFLINE-RESIZE-PASS', flush=True)


if __name__ == '__main__':
    main()
