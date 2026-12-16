#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure service during a read-only missing-mirror rebuild, not parity."""
import argparse
from contextlib import ExitStack
import errno
import hashlib
import json
import mmap
import os
import random
import secrets
import subprocess as sp
import tempfile
import threading
import time
from pathlib import Path


p = argparse.ArgumentParser(description=__doc__)
p.add_argument('cli', type=Path)
p.add_argument('scratch', type=Path)
p.add_argument('log', type=Path)
p.add_argument('--hold', action='store_true', help="hold one rebuild thread after the 16th candidate fsync")
p.add_argument('--hold-scan', action='store_true', help="hold the complete blank candidate admission scan")
p.add_argument('--swap-candidate', action='store_true', help="substitute a different file while its candidate scan is held")
p.add_argument('--private-copy-refusal', choices=('swap', 'sync-error'),
               help='refuse and resume a held private payload copy')
p.add_argument('--hold-authority', choices=('receipts', 'live-root', 'fallback-root', 'selector', 'selector-rearm'),
               help='hold a verified survivor fsync by its owner stack (requires ELF symbols)')
p.add_argument('--direct-reads', action='store_true', help='bypass the FUSE page and payload caches')
p.add_argument('--near-full', action='store_true',
               help='exercise read continuity through a capacity refusal on small members')
p.add_argument('--missing-member', choices=('first', 'second'), default='first',
               help='choose which original member is missing after the seed export')
p.add_argument('--require-pending-binding', action='store_true',
               help='require an exact pending replacement on both sides of a capacity-refusal reopen')
p.add_argument('--member-kib', type=int, help='override the disposable member size for a capacity test')
p.add_argument('--loop-members', action='store_true', help='use disposable Linux loop devices for a capacity test')
p.add_argument('--capacity-expect', choices=('refusal', 'success', 'intact'),
               help='require rebuild refusal, writable successor, or matched writable mirror without rebuild')
p.add_argument('--require-progress', action='store_true', help="require exact read completion while the rebuild thread is held")
a = p.parse_args()
if sum(bool(arm) for arm in (a.hold, a.hold_scan, a.hold_authority)) > 1:
    p.error('choose exactly one held phase')
if a.swap_candidate and not a.hold_scan:
    p.error('--swap-candidate requires --hold-scan')
if a.require_progress and not (a.hold or a.hold_scan or a.hold_authority):
    p.error('--require-progress requires a held phase')
if a.private_copy_refusal and not a.hold:
    p.error('--private-copy-refusal requires --hold')
if a.near_full and (a.hold or a.hold_scan or a.hold_authority):
    p.error('--near-full is a separate capacity test')
if (a.loop_members or a.member_kib is not None or a.capacity_expect) and not a.near_full:
    p.error('capacity options require --near-full')
if a.require_pending_binding and a.capacity_expect != 'refusal':
    p.error('--require-pending-binding requires --capacity-expect refusal')
if a.member_kib is not None and not 16384 <= a.member_kib <= 131072:
    p.error('--member-kib must be between 16384 and 131072')
a.hold = a.hold or a.hold_scan or a.hold_authority is not None
if not __debug__:
    p.error('run without -O: assertions perform and verify real I/O')
cli = a.cli.resolve(strict=True)
a.scratch = a.scratch.resolve(strict=True)
assert a.log.is_dir() and not any(a.log.glob('*.ctl.log')), 'need a fresh evidence directory'
phase_ranges = next_ranges = None
if a.hold_authority:
    functions = {
        'receipts': ('Pool::copy_missing_replica', 'Pool::write_placement_receipt_with_durability'),
        'live-root': ('PoolDatasetOwner>::reconcile_relocated_content_receipts',),
        'fallback-root': ('PoolDatasetOwner::republish_filesystem_root_for_device_reconciliation',),
        'selector': ('PoolDatasetOwner::republish_filesystem_root_for_device_reconciliation',),
        'selector-rearm': ('PoolDatasetOwner::republish_filesystem_root_for_device_reconciliation',),
    }[a.hold_authority]
    symbols = sp.check_output(['nm', '-S', '-C', '--defined-only', cli], text=True, timeout=30)
    def symbol_ranges(names):
        ranges = []
        for func in names:
            hits = [line.split(maxsplit=3) for line in symbols.splitlines() if line.endswith(func)]
            if len(hits) != 1 or len(hits[0]) != 4 or int(hits[0][1], 16) == 0:
                p.error(f'{func}: exact ELF symbol required')
            start, length = (int(value, 16) for value in hits[0][:2])
            ranges.append(f'{start:x}:{start+length:x}')
        return ','.join(ranges if len(ranges) == 2 else ranges + ['0:0'])
    phase_ranges = symbol_ranges(functions)
    if a.hold_authority == 'selector-rearm':
        next_ranges = symbol_ranges((*functions, 'Pool::finish_canonical_root_dependencies'))
if a.hold:
    shim = (a.log / 'hold.so').resolve()
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
            '-o', shim, Path(__file__).with_name('hold.c'), '-ldl'], check=True, timeout=30)
assert os.geteuid() == 0 and not os.getenv('LD_PRELOAD')
DATA = hashlib.shake_256(b'tidefs-rebuild-load-live-v1').digest(8 * 2**20)
OLD = hashlib.shake_256(b'tidefs-rebuild-load-snapshot-v1').digest(len(DATA))
NEW = hashlib.shake_256(b'tidefs-rebuild-load-resumed-v1').digest(8192)
MEMBER_BYTES = (a.member_kib or (17792 if a.near_full else 128 * 1024)) * 1024
PERIOD = 2_000_000  # 500 offered reads/s; do not skip missed arrivals.
ENV = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)


def now():
    return time.monotonic_ns()


def measure(idx, loaded):
    with tempfile.TemporaryDirectory(prefix='rebuild-', dir=a.scratch) as root, ExitStack() as devices:
        row = Path(root)
        mnt = row / 'mounted'
        mnt.mkdir()
        original, survivor, replacement = [row / n for n in ('original', 'survivor', 'replacement')]
        for path in (original, survivor, replacement):
            with path.open('xb') as f:
                f.truncate(MEMBER_BYTES)
        if a.loop_members:
            def attach(path):
                device = Path(sp.check_output(['losetup', '--find', '--show', path], text=True, timeout=15).strip())
                devices.callback(sp.run, ['losetup', '-d', device], check=True, timeout=15)
                assert device.is_block_device(), device
                assert int(sp.check_output(['blockdev', '--getsize64', device], text=True, timeout=15)) == MEMBER_BYTES
                return device

            original, survivor, replacement = (attach(path) for path in (original, survivor, replacement))
            sp.run(['udevadm', 'settle'], check=True, timeout=30)
            print('raw member KiB:', MEMBER_BYTES // 1024, '; loop paths:', original, survivor, replacement, flush=True)
        pool = 'rebuildload' + secrets.token_hex(5)
        owner = None
        worker = fresh_worker = None
        rebuild = None
        retrying = False
        gate = row / 'release.fifo'
        next_gate = row / 'next.fifo'
        if next_ranges:
            os.mkfifo(next_gate, 0o600)
        if a.hold:
            os.mkfifo(gate, 0o600)
        stop = threading.Event()
        ready = threading.Event()
        reads, failure = [], []
        fresh_read = []
        fresh_entered = threading.Event()
        start_reads = threading.Event()
        scheduled_start = None

        def mounted():
            target = str(mnt).replace('\\', '\\134').replace(' ', '\\040').replace('\t', '\\011').replace('\n', '\\012')
            return any(line.split()[4] == target for line in Path('/proc/self/mountinfo').read_text().splitlines())
        owner_log = a.log / f'{idx}.owner.log'
        run_log = a.log / f'{idx}.ctl.log'

        def ctl(*args):
            pr = sp.run([cli, *args], env=ENV, capture_output=True, text=True, timeout=120)
            with run_log.open('a') as f:
                print(args, pr.returncode, pr.stdout, pr.stderr, sep='\n', file=f)
            pr.check_returncode()
            return pr.stdout

        def mount(members, *flags):
            nonlocal owner
            assert owner is None and not mounted()
            with owner_log.open('a') as out:
                env = ENV
                if a.hold and not retrying and '--rebuild-only' in flags:
                    env = dict(ENV, LD_PRELOAD=str(shim), TIDEFS_TEST_HOLD_FIFO=str(gate),
                               TIDEFS_TEST_HOLD_CANDIDATE=str(replacement))
                    if phase_ranges is not None:
                        env.update(TIDEFS_TEST_HOLD_PHASE_SURVIVOR=str(survivor),
                                   TIDEFS_TEST_HOLD_PHASE_BINARY=str(cli),
                                   TIDEFS_TEST_HOLD_PHASE_RANGES=phase_ranges)
                    if a.hold_authority in ('selector', 'selector-rearm'):
                        env['TIDEFS_TEST_HOLD_SELECTOR'] = '1'
                    if next_ranges:
                        env.update(TIDEFS_TEST_HOLD_NEXT_FIFO=str(next_gate),
                                   TIDEFS_TEST_HOLD_NEXT_RANGES=next_ranges)
                    if a.hold_scan:
                        env['TIDEFS_TEST_HOLD_SCAN'] = '1'
                    if a.private_copy_refusal == 'sync-error':
                        env['TIDEFS_TEST_CANDIDATE_SYNC_ERROR'] = '1'
                owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mnt,
                                  *flags, '--devices', *members], env=env, stdin=sp.DEVNULL,
                                 stdout=out, stderr=sp.STDOUT)
            deadline = time.monotonic() + 30
            while not mounted() and owner.poll() is None and time.monotonic() < deadline:
                time.sleep(.01)
            assert owner.poll() is None and mounted(), owner_log.read_text()
            fs, opts = sp.check_output(['findmnt','-n','-o','FSTYPE,OPTIONS','-M',mnt], text=True, timeout=5).split()
            assert fs.startswith('fuse') and ('ro' if '--read-only' in flags else 'rw') in opts.split(',')

        def export():
            nonlocal owner
            ctl('pool', 'export', pool)
            assert owner.wait(timeout=30) == 0 and not mounted()
            owner = None

        def sync_write(name, data, mode):
            with (mnt / name).open(mode) as f:
                assert f.write(data) == len(data)
                f.flush()
                os.fsync(f.fileno())
            fd = os.open(mnt, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)

        read_flags = os.O_RDONLY | (os.O_DIRECT if a.direct_reads else 0)

        def checked_read(fd, offset, aligned):
            if aligned is None:
                actual = os.pread(fd, 16384, offset)
            else:
                assert os.preadv(fd, [aligned], offset) == len(aligned)
                actual = aligned[:]
            assert actual == DATA[offset:offset+16384], offset

        def caller(entered_gate=None):
            rng = random.Random(9125)
            try:
                aligned = mmap.mmap(-1, 16384) if a.direct_reads else None
                try:
                    fd = os.open(mnt / 'payload', read_flags)
                except BaseException:
                    if aligned is not None:
                        aligned.close()
                    raise
                try:
                    ready.set()
                    assert start_reads.wait(30), 'rebuild never reached the held candidate operation'
                    if stop.is_set():
                        return
                    scheduled = scheduled_start
                    while not stop.is_set():
                        dt = scheduled - now()
                        if dt > 0 and stop.wait(dt / 1e9):
                            break
                        offset = rng.randrange(len(DATA) // 16384) * 16384
                        entered = now()
                        if entered_gate:
                            entered_gate.set()
                        checked_read(fd, offset, aligned)
                        returned = now()
                        reads.append((scheduled, entered, returned))
                        scheduled += PERIOD
                finally:
                    os.close(fd)
                    if aligned is not None:
                        aligned.close()
            except BaseException as e:
                failure.append(e)
                ready.set()

        def fresh_caller():
            try:
                assert start_reads.wait(30), 'rebuild never reached the held candidate operation'
                if stop.is_set():
                    return
                entered = now()
                fresh_entered.set()
                # This name has not been looked up since the degraded mount.
                fd = os.open(mnt / 'fresh-link', read_flags)
                try:
                    if a.direct_reads:
                        with mmap.mmap(-1, 16384) as aligned:
                            checked_read(fd, 0, aligned)
                    else:
                        checked_read(fd, 0, None)
                    fresh_read.append((entered, now()))
                finally:
                    os.close(fd)
            except BaseException as e:
                failure.append(e)
                fresh_entered.set()

        def join_readers():
            for thread in (worker, fresh_worker):
                if thread is not None:
                    thread.join(20)
                    assert not thread.is_alive()

        try:
            backing = '--zero' if a.loop_members else '--file-devices'
            ctl('pool', 'create', pool, backing, '--no-mount', '--redundancy',
                'replicated=2', '--devices', original, survivor)
            mount((original, survivor))
            sync_write('payload', OLD, 'xb')
            ctl('snapshot', 'create', pool+'@retained')
            sync_write('payload', DATA, 'wb')
            if a.hold:
                os.link(mnt / 'payload', mnt / 'fresh-link')
                fd = os.open(mnt, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
            if a.near_full:
                fs = os.statvfs(mnt)
                avail = fs.f_frsize * fs.f_bavail
                if a.member_kib is None:
                    assert avail <= 128 * 1024, (avail, fs)
                print(f'near-full seed: {avail} mounted bytes available', flush=True)
            if a.capacity_expect == 'intact':
                export()
                mount((original, survivor))
                sync_write('first-after-rebuild', NEW, 'xb')
                export()
                mount((original, survivor), '--read-only')
                assert (mnt/'payload').read_bytes() == DATA and (mnt/'first-after-rebuild').read_bytes() == NEW
                ctl('snapshot', 'extract', pool+'@retained', 'payload', '-o', row/'retained')
                assert (row/'retained').read_bytes() == OLD
                export()
                print('matched intact write and exact cold readback passed', flush=True)
                return
            devices = json.loads(ctl('device', 'status', pool, '--json'))['members']
            known = {Path(d['runtime_locator']).resolve(): d['device_guid'] for d in devices}
            assert set(known) == {original, survivor}, devices
            export()
            if a.missing_member == 'second':
                original, survivor = survivor, original
            if not a.loop_members:
                original.rename(row/'detached')
            mount((survivor,), '--read-only', '--rebuild-only')
            degraded = json.loads(ctl('device', 'status', pool, '--json'))
            assert [d['device_guid'] for d in degraded['members'] if not d['present']] == [known[original]], degraded
            try:
                sync_write('forbidden', b'bad', 'xb')
            except OSError as e:
                assert e.errno == errno.EROFS, e
            else:
                raise AssertionError('degraded durable write unexpectedly succeeded')
            # Equal warm-up in both arms. Results describe the warm profile.
            assert (mnt/'payload').read_bytes() == DATA
            def begin_reader(entered=None):
                nonlocal worker
                worker = threading.Thread(target=caller, args=(entered,), daemon=True)
                worker.start()
                assert ready.wait(5) and not failure, failure

            request = [cli, 'device', 'rebuild', pool, known[original], replacement, '--json']
            entered = threading.Event() if a.hold else None
            if loaded:
                begin_reader(entered)
            if a.hold:
                fresh_worker = threading.Thread(target=fresh_caller, daemon=True)
                fresh_worker.start()
            if loaded and not a.hold:
                scheduled_start = now() + PERIOD
                start_reads.set()
            def media_digest(path):
                with path.open('rb') as f:
                    return hashlib.file_digest(f, 'sha256').digest()

            if a.swap_candidate:
                before = [media_digest(survivor), media_digest(replacement)]
                displaced = row / 'displaced'
            begin = now()
            hold_begin = hold_released = next_begin = next_released = None
            rebuild = sp.Popen(request, env=ENV, stdout=sp.PIPE, stderr=sp.PIPE, text=True)
            if a.hold:
                # Nonblocking FIFO open succeeds only after the actual candidate caller
                # enters the handoff. No process-wide stop or artificial read delay.
                deadline = time.monotonic() + 10
                while True:
                    assert rebuild.poll() is None and owner.poll() is None
                    try:
                        release_fd = os.open(gate, os.O_WRONLY | os.O_NONBLOCK)
                        break
                    except OSError as e:
                        assert e.errno == errno.ENXIO and time.monotonic() < deadline, e
                        time.sleep(.002)
                with os.fdopen(release_fd, 'wb', buffering=0) as release_file:
                    hold_begin = now()
                    scheduled_start = now() + PERIOD
                    start_reads.set()
                    try:
                        assert entered.wait(5) and fresh_entered.wait(5) and not failure, failure
                        time.sleep(.25)
                        if a.private_copy_refusal:
                            # This observation itself needs the mounted owner.
                            # Timeout is a fixture failure, not permission to publish.
                            during = json.loads(ctl('device', 'status', pool, '--json'))
                            pending = during['replacement']
                            assert pending['state'] == 'pending' and not pending['complete'], pending
                            assert pending['objects_rebuilt'] == 0, pending
                            predecessor_image = media_digest(survivor)
                            candidate_image = media_digest(replacement)
                        if a.swap_candidate or a.private_copy_refusal == 'swap':
                            displaced = row / 'displaced'
                            replacement.rename(displaced)
                            with replacement.open('xb') as f:
                                f.truncate(MEMBER_BYTES)
                    finally:
                        hold_released = now()
                        assert release_file.write(b'R') == 1
            if next_ranges:
                deadline = time.monotonic() + 8
                while True:
                    assert rebuild.poll() is None and owner.poll() is None
                    try:
                        release_fd = os.open(next_gate, os.O_WRONLY | os.O_NONBLOCK)
                        break
                    except OSError as e:
                        assert e.errno == errno.ENXIO and time.monotonic() < deadline, e
                        time.sleep(.002)
                with os.fdopen(release_fd, 'wb', buffering=0) as release_file:
                    next_begin = now()
                    try:
                        time.sleep(.25)
                    finally:
                        next_released = now()
                        assert release_file.write(b'R') == 1
            stdout, stderr = rebuild.communicate(timeout=120)
            rebuilt = now()
            stop.set()
            with run_log.open('a') as f:
                print(request[1:], rebuild.returncode, stdout, stderr, sep='\n', file=f)
            if a.near_full and rebuild.returncode != 0:
                result = json.loads(stdout)
                assert 'no space left on device' in result['error'], result
                assert result['status'] == 'refused' and result['namespace_read_only']
                assert not result['topology_committed'] and not result['ok'], result
                worker.join(20)
                assert not worker.is_alive()
                same_mount_error = None
                try:
                    assert (mnt/'payload').read_bytes() == DATA
                except OSError as e:
                    same_mount_error = errno.errorcode.get(e.errno, str(e.errno))
                try:
                    sync_write('after-space-refusal', b'bad', 'xb')
                except OSError as e:
                    assert e.errno == errno.EROFS, e
                else:
                    raise AssertionError('space refusal enabled writes')
                assert not (mnt/'forbidden').exists() and not (mnt/'after-space-refusal').exists()
                assert reads, 'the checked reader did not complete any reads'
                print('same mount after space refusal:', same_mount_error or 'exact bytes', flush=True)
                export()
                mount((survivor,), '--read-only', '--rebuild-only')
                assert (mnt/'payload').read_bytes() == DATA
                evidence = json.loads(ctl('device','status',pool,'--json')).get('replacement')
                if a.require_pending_binding:
                    assert evidence and evidence['topology_commit_pending'], evidence
                    assert evidence['old_device_guid'] == known[original], evidence
                    assert evidence['new_device_path'] == str(replacement), evidence
                if evidence is not None:
                    assert not evidence['complete'] and evidence['new_device_guid'] == result['new_device_guid']
                ctl('snapshot', 'extract', pool+'@retained', 'payload', '-o', row/'retained')
                assert (row/'retained').read_bytes() == OLD
                print('cold survivor recovered exact live and retained bytes', flush=True)
                export()
                assert same_mount_error is None and not failure, (
                    'capacity refusal interrupted exact reads', same_mount_error, failure)
                assert a.capacity_expect != 'success', 'expected a writable successor, got capacity refusal'
                return
            if a.swap_candidate:
                assert rebuild.returncode != 0 and 'lost its exact recovery binding' in stdout + stderr, (stdout, stderr)
                join_readers()
                assert not failure, failure
                assert any(hold_begin <= t < hold_released for _, _, t in reads)
                status = json.loads(ctl('device', 'status', pool, '--json'))
                assert status.get('replacement') is None, status
                assert before == [media_digest(survivor), media_digest(replacement)]
                assert media_digest(displaced) == before[1]
                assert (mnt/'payload').read_bytes() == DATA
                print('swapped candidate refused unchanged; no lifecycle selection', flush=True)
                export()
                return
            if a.private_copy_refusal:
                expected = ('private candidate' if a.private_copy_refusal == 'swap'
                            else 'Input/output error')
                assert rebuild.returncode != 0 and expected in stdout + stderr, (stdout, stderr)
                join_readers()
                assert not failure, failure
                assert any(hold_begin <= t < hold_released for _, _, t in reads)
                after = json.loads(ctl('device', 'status', pool, '--json'))
                assert after['replacement'] == pending, (after, pending)
                assert media_digest(survivor) == predecessor_image
                assert (mnt/'payload').read_bytes() == DATA
                if a.private_copy_refusal == 'swap':
                    with replacement.open('rb') as f:
                        blank = hashlib.file_digest(f, 'sha256').digest()
                    assert blank == hashlib.sha256(bytes(MEMBER_BYTES)).digest()
                    assert media_digest(displaced) == candidate_image
                    displaced.replace(replacement)
                else:
                    assert media_digest(replacement) == candidate_image
                export()
                retrying = True
                mount((survivor,), '--read-only', '--rebuild-only')
                assert (mnt/'payload').read_bytes() == DATA
                stdout = ctl('device', 'rebuild', pool, known[original], replacement, '--json')
                assert json.loads(stdout)['new_device_guid'] == pending['new_device_guid']
                rebuilt = now()
                print(f'{a.private_copy_refusal}: refused before successor receipt; cold resume kept GUID', flush=True)
            else:
                assert rebuild.returncode == 0, (stdout, stderr)
            outcome = json.loads(stdout)
            join_readers()
            assert not failure, failure
            if loaded and not a.hold:
                assert any(begin <= s <= t <= rebuilt for s, _, t in reads), 'no checked read completed during rebuild'
            if a.hold:
                assert any(hold_begin <= t < hold_released for _, t, _ in reads), 'read did not enter in hold window'
            assert outcome['status'] == 'completed' and outcome['topology_committed'] is True
            assert outcome['namespace_read_only'] is True and outcome['objects_failed'] == 0
            assert outcome['objects_rebuilt'] == outcome['verified_receipt_count'] == outcome['objects_total'] > 0
            assert (mnt/'payload').read_bytes() == DATA and not (mnt/'forbidden').exists()
            if a.hold:
                assert (mnt/'fresh-link').read_bytes() == DATA
            export()
            mount((survivor, replacement))
            try:
                sync_write('first-after-rebuild', NEW, 'xb')
            except OSError as e:
                if not a.near_full or e.errno != errno.ENOSPC:
                    raise
                st = json.loads(ctl('device', 'status', pool, '--json'))
                assert st['health'] == 'Online' and st['access'] == 'ReadWrite', st
                assert (mnt/'payload').read_bytes() == DATA
                # The failed new write was never acknowledged durable. Stop
                # the writer before checking the two acknowledged versions.
                owner.kill()
                owner.wait(timeout=20)
                owner = None
                if mounted():
                    sp.run(['fusermount3', '-u', mnt], check=True, timeout=15)
                mount((survivor, replacement), '--read-only')
                assert (mnt/'payload').read_bytes() == DATA
                ctl('snapshot', 'extract', pool+'@retained', 'payload', '-o', row/'retained')
                assert (row/'retained').read_bytes() == OLD
                export()
                raise AssertionError('topology committed without room for first durable write') from e
            durable = now()
            status = json.loads(ctl('device', 'status', pool, '--json'))
            assert status['health'] == 'Online' and status['access'] == 'ReadWrite'
            assert {d['device_guid'] for d in status['members']} == {known[survivor], outcome['new_device_guid']}
            scrub = json.loads(ctl('pool', 'scrub', pool, '--json'))
            assert scrub['pass'] and scrub['blocks_scanned'] > 0
            export()
            mount((survivor, replacement), '--read-only')
            assert (mnt/'payload').read_bytes() == DATA and (mnt/'first-after-rebuild').read_bytes() == NEW
            ctl('snapshot', 'extract', pool+'@retained', 'payload', '-o', row/'retained')
            assert (row/'retained').read_bytes() == OLD
            export()
            assert a.capacity_expect != 'refusal', 'expected a capacity refusal, got a writable successor'
            stats = dict(index=idx, loaded=loaded, period_ns=PERIOD, rebuild_begin_ns=begin,
                         rebuild_done_ns=rebuilt, durable_write_ns=durable,
                         object_receipts=outcome['verified_receipt_count'], reads=reads,
                         hold_begin_ns=hold_begin, hold_release_ns=hold_released,
                         held_authority_phase=a.hold_authority,
                         next_hold_begin_ns=next_begin, next_hold_release_ns=next_released,
                         fresh_enter_ns=fresh_read[0][0] if fresh_read else None,
                         fresh_read_ns=fresh_read[0][1] if fresh_read else None,
                         direct_reads=a.direct_reads,
                         seed_live_bytes=len(DATA), seed_retained_bytes=len(OLD),
                         nominal_member_bytes=MEMBER_BYTES,
                         live_sha256=hashlib.sha256(DATA).hexdigest(),
                         snapshot_sha256=hashlib.sha256(OLD).hexdigest())
            (a.log / f'{idx}.json').write_text(json.dumps(stats)+'\n')
            print(idx, 'paced' if loaded else 'idle', (rebuilt-begin)/1e6,
                  (durable-begin)/1e6, len(reads), flush=True)
            if a.hold:
                completed = sum(hold_begin <= t < hold_released for _, _, t in reads)
                fresh_completed = bool(fresh_read and hold_begin <= fresh_read[0][0]
                                       <= fresh_read[0][1] < hold_released)
                print('exact_reads_completed_while_held=', completed,
                      'fresh_open_and_read_completed_while_held=', fresh_completed, flush=True)
                if a.hold_authority in ('selector', 'selector-rearm'):
                    assert not completed and not fresh_completed, (completed, fresh_completed)
                    assert fresh_read and any(t >= hold_released for _, _, t in reads)
                    if next_ranges:
                        completed_before_next_release = sum(
                            hold_begin <= start < hold_released <= end < next_released
                            for _, start, end in reads)
                        print('selector_entries_completed_before_next_release=',
                              completed_before_next_release, flush=True)
                        assert completed_before_next_release, (
                            'no read entered at the selector and completed before the next hold released')
                        assert hold_begin <= fresh_read[0][0] < hold_released <= fresh_read[0][1] < next_released, (
                            'the lookup/open/read did not cross the selector before the next hold released')
                elif a.require_progress:
                    assert completed and fresh_completed, (
                        f'held read progress: pre-opened={completed}, fresh={fresh_completed}')
        finally:
            stop.set()
            start_reads.set()
            if rebuild is not None and rebuild.poll() is None:
                rebuild.kill()
                rebuild.wait(timeout=20)
            if owner is not None:
                if owner.poll() is None:
                    owner.kill()
                owner.wait(timeout=20)
            if mounted():
                sp.run(['fusermount3','-u',mnt], check=True, timeout=15)
            join_readers()
            assert not mounted()


for idx, loaded in enumerate((True,) if a.hold or a.near_full else (False, True, True, False, False, True)):
    measure(idx, loaded)
