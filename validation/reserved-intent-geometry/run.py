#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise reserved raw Store import with complete and incomplete activation."""

import argparse
import hashlib
import os
import re
import resource
import signal
import secrets
import shutil
import subprocess as sp
import tempfile
import time
from pathlib import Path


parser = argparse.ArgumentParser(description=__doc__)
for name in ('old', 'current', 'stamper', 'scratch'):
    parser.add_argument(name, type=lambda s: Path(s).resolve(strict=True))
parser.add_argument('--rename-replay', type=lambda s: Path(s).resolve(strict=True))
parser.add_argument('--bindings', type=lambda s: Path(s).resolve(strict=True))
parser.add_argument('--fail-transfer', type=lambda s: Path(s).resolve(strict=True))
args = parser.parse_args()
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert not list(Path('/sys/fs/fuse/connections').iterdir()), 'expected a disposable host'
assert args.old != args.current and args.scratch.is_dir()
assert args.bindings or args.rename_replay or not args.fail_transfer
env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
name = 'qaintent' + secrets.token_hex(4)
payload = hashlib.shake_256(b'committed before reservation').digest(128 << 10)
successor = hashlib.shake_256(b'committed after reservation').digest(128 << 10)


def ctl(cli, *command):
    result = sp.run([cli, 'pool', *command], env=env, text=True, capture_output=True, timeout=15)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return result.stdout


with tempfile.TemporaryDirectory(prefix='reserved-geometry-', dir=args.scratch) as root:
    root = Path(root)
    image, point = root / 'member.img', root / 'mount'
    point.mkdir()
    with image.open('xb') as media:
        media.truncate(128 << 20)
    owner = None
    entry = point / 'file'
    log = root / 'mount.log'

    def sha():
        with image.open('rb') as media:
            return hashlib.file_digest(media, 'sha256').hexdigest()

    def import_args(cli, readonly):
        opts = ['--read-only'] if readonly else []
        return [cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                '-o', 'noatime', *opts, '--devices', image]

    def mount(cli, readonly=False):
        global owner
        with log.open('ab') as out:
            owner = sp.Popen(import_args(cli, readonly), env=env, stdout=out, stderr=sp.STDOUT)
        until = time.monotonic() + 8
        while time.monotonic() < until:
            assert owner.poll() is None, log.read_text()
            if os.path.ismount(point):
                seen = sp.run([cli, 'pool', 'status', name], env=env, capture_output=True, timeout=2)
                if seen.returncode == 0:
                    return
            time.sleep(.025)
        raise AssertionError('mount did not become ready')

    def unmount(cli):
        ctl(cli, 'export', name)
        assert owner.wait(timeout=10) == 0 and not os.path.ismount(point)

    def write(path, data, mode):
        with path.open(mode, buffering=0) as writer:
            assert writer.write(data) == len(data)
            os.fsync(writer.fileno())

    try:
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
        ctl(args.current, 'create', name, '--file-devices', '--no-mount', '--devices', image)
        mount(args.old)
        write(entry, payload, 'xb')
        unmount(args.old)
        initial = sha()
        original = root / 'initial.img'
        shutil.copyfile(image, original)

        def stamp(cut):
            fixture = sp.run([args.stamper, 'store::block_device_open_tests::stamp_reserved_intent_fixture',
                              '--exact', '--ignored', '--nocapture'], capture_output=True, text=True, timeout=20,
                             env=dict(env, TIDEFS_QA_INTENT_MEDIA=str(root), TIDEFS_QA_INTENT_CUT=cut))
            assert fixture.returncode == 0, (fixture.stdout, fixture.stderr)
            line, = [line for line in fixture.stdout.splitlines() if line.startswith('reserved fixture: ')]
            return tuple(map(int, line.removeprefix('reserved fixture: ').split()))

        def refuse(cli, readonly, expected):
            digest = sha()
            result = sp.run(import_args(cli, readonly), env=env, capture_output=True, text=True, timeout=12)
            assert result.returncode != 0 and expected in result.stderr, result
            assert not os.path.ismount(point) and sha() == digest

        for cut in ('header-only', 'labels-only', 'backup-only-v2', 'primary-only',
                    'backup-only', 'torn-backup'):
            assert sha() == initial
            stamp(cut)
            for readonly in (True, False):
                refuse(args.current, readonly, 'reserved intent arena')
                if cut == 'header-only':
                    refuse(args.old, readonly, 'incompatible version')
            print(f'{cut}: RO/RW refused; image unchanged', flush=True)
            shutil.copyfile(original, image)

        start, end = stamp('complete')
        marked = sha()
        assert marked != initial
        for readonly in (True, False):
            refuse(args.old, readonly, 'unsupported feature flags 0x0000000000000800')
        print('complete: older CLI refused RO/RW; image unchanged', flush=True)

        mount(args.current, readonly=True)
        assert entry.read_bytes() == payload
        unmount(args.current)
        assert sha() == marked
        mount(args.current)
        assert entry.read_bytes() == payload
        with image.open('rb') as media:
            prefix = media.read(40)
        pool_id, member_id = prefix[8:24].hex(), prefix[24:40].hex()
        candidate = root / 'candidate.img'
        with candidate.open('xb') as blank:
            blank.truncate(128 << 20)
        stable = sha()
        for command in (('offline', name, member_id), ('online', name, member_id),
                        ('remove', name, image), ('replace', name, image, candidate)):
            result = sp.run([args.current, 'device', *command], env=env, text=True, capture_output=True, timeout=15)
            assert result.returncode != 0 and 'reserved intent arena' in result.stderr + result.stdout, result
            assert sha() == stable and candidate.stat().st_blocks == 0
        print('mounted topology changes refused before member or candidate writes', flush=True)
        write(entry, successor, 'wb')
        if args.bindings:
            for leaf in ('alpha', 'beta', 'extra'):
                created = sp.run([args.current, 'filesystem', 'create', f'{name}/{leaf}', '--no-mount'],
                                 env=env, text=True, capture_output=True, timeout=15)
                assert created.returncode == 0, created
        unmount(args.current)
        updated = sha()
        assert updated != marked
        for opts in ([], ['--zero-superblock']):
            result = sp.run([args.current, 'pool', 'destroy', name, '--confirm-uuid', pool_id,
                             *opts, '--devices', image], env=env, text=True, capture_output=True, timeout=15)
            assert result.returncode != 0 and 'reserved intent arena' in result.stderr + result.stdout, result
            assert sha() == updated
        print('offline destroy and label zeroing refused; image unchanged', flush=True)
        export = sp.run([args.stamper, 'store::block_device_open_tests::export_reserved_intent_fixture',
                         '--exact', '--ignored', '--nocapture'], capture_output=True, text=True, timeout=20,
                        env=dict(env, TIDEFS_QA_INTENT_MEDIA=str(root)))
        assert export.returncode == 0, (export.stdout, export.stderr)
        print('generic Pool export preserved both physical-capacity labels', flush=True)
        if args.rename_replay:
            baseline = root / 'before-rename.img'
            shutil.copyfile(image, baseline)

            def rename_replay(mode, selected_at_death=None, **options):
                fixture = sp.run([args.rename_replay, 'reserved_rename::tests::replay_rename_fixture',
                                  '--exact', '--ignored', '--nocapture'], capture_output=True, text=True,
                                 timeout=30, env=dict(env, TIDEFS_QA_INTENT_MEDIA=str(root),
                                                      TIDEFS_QA_INTENT_POOL=name, TIDEFS_QA_INTENT_REPLAY=mode,
                                                      **options))
                if selected_at_death is None:
                    assert fixture.returncode == 0, (fixture.stdout, fixture.stderr)
                    print(fixture.stdout, flush=True)
                    return fixture.stderr
                marker = f'reserved rename process death: after-selection={str(selected_at_death).lower()}'
                assert fixture.returncode == -signal.SIGABRT and marker in fixture.stderr, fixture
                print(marker, flush=True)

            def refuse_both(message):
                for readonly in (True, False):
                    refuse(args.current, readonly, message)
                print(f'RO/RW mount refused without writes: {message}', flush=True)

            rename_replay('reserve-fresh')
            virgin = root / 'virgin-reservation.img'
            shutil.copyfile(image, virgin)
            before = sha()
            rename_replay('check-inactive')
            assert sha() == before
            mount(args.current, readonly=True)
            assert entry.read_bytes() == successor
            unmount(args.current)
            assert sha() == before
            for occupied in ('foreign-second-head', 'occupied-first-record'):
                rename_replay(occupied)
                before = sha()
                rename_replay('activation-refused')
                assert sha() == before
                if os.environ.get('TIDEFS_QA_INTENT_EXPECT_STALE_SELECTOR') != '1':
                    refuse_both('inactive reserved extent contains log activity')
                shutil.copyfile(virgin, image)
            print('non-genesis second head and occupied first record refused before writes', flush=True)

            selector_offsets = (282624, 286720, 290816)

            def selector_rows(media):
                with media.open('rb') as raw:
                    rows = []
                    for offset in selector_offsets:
                        raw.seek(offset)
                        rows.append(raw.read(80))
                    assert all(len(row) == 80 for row in rows)
                    return rows

            def write_selector_rows(rows):
                with image.open('r+b', buffering=0) as raw:
                    for offset, row in zip(selector_offsets, rows, strict=True):
                        raw.seek(offset)
                        assert raw.write(row) == 80
                    os.fsync(raw.fileno())

            inactive_selectors = selector_rows(virgin)
            assert inactive_selectors[0] == inactive_selectors[1] == inactive_selectors[2]

            def genesis_sectors():
                with image.open('rb') as raw:
                    raw.seek(start)
                    return raw.read(4096), raw.read(4096)

            if args.fail_transfer:
                for mode, fault, witness in (
                    ('activation-genesis-error', 'short', 'INTENT SHORT PWRITE'),
                    ('activation-selector-error', 'selector-prefix-eio', 'INTENT SELECTOR EIO'),
                ):
                    stderr = rename_replay(mode, LD_PRELOAD=str(args.fail_transfer), TIDEFS_QA_INTENT_FAULT=fault,
                                           TIDEFS_QA_INTENT_MEMBER=str(image),
                                           TIDEFS_QA_INTENT_ARM=str(root / 'genesis.armed'))
                    assert stderr.count(witness) == 1, stderr
                    first, second = genesis_sectors()
                    assert first.startswith(b'TFSILH02')
                    if mode == 'activation-genesis-error':
                        assert first[1024:] == bytes(3072) and second == bytes(4096)
                    else:
                        assert second.startswith(b'TFSILH02') and first[4064:] != bytes(32)
                    before = sha()
                    rename_replay('check-inactive')
                    assert sha() == before
                    mount(args.current, readonly=True)
                    assert entry.read_bytes() == successor
                    unmount(args.current)
                    assert sha() == before
                    rename_replay('activate-fresh')
                    rename_replay('check-active')
                    shutil.copyfile(virgin, image)
            rename_replay('activation-root-error')
            rename_replay('check-active')
            before = sha()
            rename_replay('activation-refused')
            assert sha() == before
            virgin.unlink()
            for readonly in (True, False):
                mount(args.current, readonly=readonly)
                assert entry.read_bytes() == successor and not (point / 'replayed').exists()
                inode = entry.stat().st_ino
                unmount(args.current)
            rename_replay('erase-head')
            before = sha()
            rename_replay('activation-refused')
            assert sha() == before
            refuse_both('invalid reserved intent head')
            shutil.copyfile(baseline, image)
            rename_replay('mismatch')
            rename_replay('refuse')
            shutil.copyfile(baseline, image)
            rename_replay('stage')
            refuse_both('reserved intent log requires explicit replay before mount')
            staged = root / 'selected-intent.img'
            shutil.copyfile(image, staged)
            renamed = point / 'replayed'
            cuts = ['die-before-selection', 'die-after-selection', 'uncertain']
            if args.fail_transfer:
                cuts.extend(['selector-prefix-eio', 'selector-full-eio'])

            for cut in cuts:
                shutil.copyfile(staged, image)
                if cut.startswith('selector-'):
                    stderr = rename_replay(cut, LD_PRELOAD=str(args.fail_transfer), TIDEFS_QA_INTENT_FAULT=cut,
                                           TIDEFS_QA_INTENT_MEMBER=str(image),
                                           TIDEFS_QA_INTENT_ARM=str(root / 'selector.armed'))
                    (offset, written), = re.findall(r'INTENT SELECTOR EIO offset=(\d+) bytes=(\d+)', stderr)
                    slot = (282624, 286720).index(int(offset))
                    amount = 24 if cut == 'selector-prefix-eio' else 80
                    assert int(written) == amount
                    prior, observed = selector_rows(staged), selector_rows(image)
                    assert prior[0] == prior[1] == prior[2]
                    assert observed[slot ^ 1] == prior[slot ^ 1]
                    assert observed[2] != prior[2]
                    assert observed[slot] == observed[2][:amount] + prior[slot][amount:]
                    print(f'{cut}: first selector changed by exactly {amount} bytes of its new encoding; mate unchanged', flush=True)
                elif cut == 'uncertain':
                    rename_replay(cut)
                else:
                    rename_replay(cut, selected_at_death=(cut == 'die-after-selection'))
                if cut in ('die-before-selection', 'selector-prefix-eio'):
                    refuse_both('reserved intent log requires explicit replay before mount')
                    rename_replay('replay')
                rename_replay('covered')
                mount(args.current, readonly=True)
                assert not entry.exists() and renamed.read_bytes() == successor
                assert renamed.stat().st_ino == inode
                unmount(args.current)
                print(f'{cut}: mounted rename recovery preserved source inode and payload', flush=True)
            staged.unlink()
            mount(args.current)
            assert not entry.exists() and renamed.read_bytes() == successor and renamed.stat().st_ino == inode
            unmount(args.current)
            successor_digest = sha()
            active_selectors = selector_rows(image)
            assert active_selectors[0] == active_selectors[1] == active_selectors[2]
            assert int.from_bytes(active_selectors[0][:8], 'little') > int.from_bytes(inactive_selectors[0][:8], 'little')
            write_selector_rows(inactive_selectors)
            assert sha() != successor_digest
            # Only the ordinary choice descriptors moved. The log still has
            # the selected rename record and its two heads.
            rename_replay('check-inactive')
            if os.environ.get('TIDEFS_QA_INTENT_EXPECT_STALE_SELECTOR') == '1':
                mount(args.current, readonly=True)
                assert not renamed.exists() and entry.read_bytes() == successor and entry.stat().st_ino == inode
                unmount(args.current)
                print('control: older bound selector exposed the stale predecessor', flush=True)
            else:
                refuse_both('inactive reserved extent contains log activity')
            write_selector_rows(active_selectors)
            assert sha() == successor_digest, 'rollback trial changed bytes outside selector rows'
            mount(args.current, readonly=True)
            assert not entry.exists() and renamed.read_bytes() == successor and renamed.stat().st_ino == inode
            unmount(args.current)
            rename_replay('restore-genesis')
            rename_replay('refuse-old-head')
            refuse_both('reserved intent heads precede selected Pool coverage')
            shutil.copyfile(baseline, image)
            if args.bindings:
                rename_replay('activate-child')
                mount(args.current)
                sibling = root / 'sibling'
                sibling.mkdir()
                for readonly in (True, False):
                    prior = sha()
                    result = sp.run([args.current, 'filesystem', 'mount', f'{name}/alpha', sibling,
                                     *(['--read-only'] if readonly else [])], env=env, capture_output=True,
                                    text=True, timeout=15)
                    assert result.returncode != 0, result
                    assert 'requires explicit replay before mount' in result.stderr + result.stdout, result
                    assert not os.path.ismount(sibling) and sha() == prior
                    assert entry.read_bytes() == successor
                unmount(args.current)
                print('RO/RW live attachment refused only the active child with pending replay', flush=True)
                shutil.copyfile(baseline, image)
            baseline.unlink()
        if args.bindings:
            def check_bindings(**opts):
                bound = sp.run([args.bindings, 'reserved_intent::tests::selected_extent_fixture',
                                '--exact', '--ignored', '--nocapture'], capture_output=True, text=True,
                               timeout=30, env=dict(env, TIDEFS_QA_INTENT_MEDIA=str(root),
                                                    TIDEFS_QA_INTENT_POOL=name, **opts))
                assert bound.returncode == 0, (bound.stdout, bound.stderr)
                print(bound.stdout, flush=True)
                return bound.stderr

            check_bindings()
            mount(args.current)
            recreated = sp.run([args.current, 'filesystem', 'create', f'{name}/alpha', '--no-mount'],
                               env=env, text=True, capture_output=True, timeout=15)
            assert recreated.returncode == 0, recreated
            unmount(args.current)
            before = sha()
            check_bindings(TIDEFS_QA_INTENT_CHECK_RECREATED='1')
            assert sha() == before
            if args.fail_transfer:
                baseline = root / 'before-transfer.img'
                shutil.copyfile(image, baseline)
                for fault, witness in [('short', 'INTENT SHORT PWRITE'),
                                       ('barrier', 'INTENT FDATASYNC EIO')]:
                    stderr = check_bindings(LD_PRELOAD=str(args.fail_transfer), TIDEFS_QA_INTENT_FAULT=fault,
                                            TIDEFS_QA_INTENT_MEMBER=str(image),
                                            TIDEFS_QA_INTENT_ARM=str(root / 'transfer.armed'))
                    assert stderr.count(witness) == 1, stderr
                    with baseline.open('rb') as prior, image.open('rb') as actual:
                        prior.seek(start)
                        actual.seek(start)
                        expected = bytearray(prior.read(end - start))
                        changed = 1024 if fault == 'short' else 4096
                        expected[:changed] = b'\x61' * changed
                        assert actual.read(end - start) == expected
                    shutil.copyfile(baseline, image)
                assert sha() == before
            baseline = root / 'before-head.img'
            shutil.copyfile(image, baseline)
            head = sp.run([args.bindings, 'reserved_intent_head::tests::head_cut_fixture',
                           '--exact', '--ignored', '--nocapture'], capture_output=True, text=True,
                          timeout=45, env=dict(env, TIDEFS_QA_INTENT_MEDIA=str(root), TIDEFS_QA_INTENT_POOL=name))
            assert head.returncode == 0, (head.stdout, head.stderr)
            print(head.stdout, flush=True)
            shutil.copyfile(baseline, image)
            baseline.unlink()
            assert sha() == before
        exported = sha()
        mount(args.current, readonly=True)
        assert entry.read_bytes() == successor
        unmount(args.current)
        assert sha() == exported
        with image.open('rb') as media:
            media.seek(start)
            expected = bytearray(b'\xa7' * (end - start))
            if args.bindings:
                half = len(expected) // 2
                expected[half - 4096:half] = b'\x53' * 4096
                expected[half:half + 4096] = b'\x9c' * 4096
            assert media.read(end - start) == expected
        print(f'current: exact predecessor and synced successor; exact reserved bytes [{start}, {end})', flush=True)
    except BaseException:
        if log.exists():
            print(log.read_text(), flush=True)
        raise
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=5)
        if os.path.ismount(point):
            sp.run(['umount', '--no-canonicalize', point], timeout=5, check=True)
