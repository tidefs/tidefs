# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import fcntl
import hashlib
import json
import os
import re
import secrets
import struct
import subprocess as sp
import sys
import time
from pathlib import Path

if len(sys.argv) not in (3, 4) or (len(sys.argv) == 4 and sys.argv[3] != '--block-attach'):
    raise SystemExit(f"usage: {sys.argv[0]} CLI SCRATCH [--block-attach]")
check_block_attach = len(sys.argv) == 4
cli = Path(sys.argv[1]).resolve(strict=True)
root = Path(sys.argv[2]).resolve(strict=True)
if not root.is_dir() or root.stat().st_uid != os.geteuid() or root.stat().st_mode & 0o077 or any(root.iterdir()):
    raise SystemExit("scratch directory must be empty, private, and owned by the caller")

MEMBER = 96 * 2**20
LABEL = 256 * 2**10
payload = hashlib.shake_256(b'overlapping-member-range').digest(131072 + 313)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('LD_PRELOAD', None)


def settle():
    sp.run(['udevadm', 'settle'], check=True, timeout=30)


def test(row):
    pool = 's4alias' + secrets.token_hex(5)
    separate, shared, mnt = (row / n for n in ('separate.img', 'shared.img', 'mnt'))
    mnt.mkdir(mode=0o700)
    for path, size in ((separate, MEMBER), (shared, 2 * MEMBER)):
        with path.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, size)
    loops, owner = [], None

    def loop(path, offset):
        dev = sp.check_output(['losetup', '--offset', str(offset), '--sizelimit', str(MEMBER),
                               '--show', '--find', path], text=True, timeout=20).strip()
        assert re.fullmatch(r'/dev/loop[0-9]+', dev)
        loops.append(dev)
        with open(dev, 'rb', buffering=0) as f:
            status = bytearray(232)
            fcntl.ioctl(f, 0x4c05, status, True)
        geometry = struct.unpack_from('=5Q', status)
        st = path.stat()
        assert geometry == (st.st_dev, st.st_ino, 0, offset, MEMBER), geometry
        assert int(sp.check_output(['blockdev', '--getsize64', dev], timeout=15)) == MEMBER
        print(f'{dev}: backing={st.st_dev}:{st.st_ino} offset={offset} length={MEMBER}', flush=True)
        return dev

    def ctl(*a):
        p = sp.run([cli, *map(str, a)], text=True, capture_output=True, env=env, timeout=60)
        print('CTL', a[:3], p.returncode, p.stdout.strip(), p.stderr.strip(), flush=True)
        assert p.returncode == 0, p
        return p

    def mount(phase, paths, *flags, refuse_overlap=False):
        nonlocal owner
        assert owner is None and not os.path.ismount(mnt)
        log = row / (phase + '.log')
        with log.open('xb') as f:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mnt,
                              *flags, '--devices', *paths],
                             stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT, env=env)
        stop = time.monotonic() + 15
        while not os.path.ismount(mnt) and owner.poll() is None and time.monotonic() < stop:
            time.sleep(.025)
        if refuse_overlap:
            status = owner.poll()
            assert status == 1 and not os.path.ismount(mnt), (phase, status, log.read_text())
            owner = None
            output = log.read_text()
            assert 'pool import failed: overlapping Pool member media ranges' in output, output
            assert all(p in output for p in paths), output
            print(f'{phase}: {output.strip()}', flush=True)
            return
        assert os.path.ismount(mnt) and owner.poll() is None, (phase, log.read_text())
        typ, opts = sp.check_output(['findmnt','-n','-o','FSTYPE,OPTIONS','-M',mnt],text=True,timeout=6).split()
        assert typ == 'fuse' and ('ro' if '--read-only' in flags else 'rw') in opts.split(',')

    def export(*args):
        nonlocal owner
        ctl('pool', 'export', pool, *args)
        assert owner.wait(timeout=12) == 0 and not os.path.ismount(mnt)
        owner = None

    def roster():
        data = json.loads(ctl('device', 'status', pool, '--json').stdout)
        members = {d['runtime_locator']: d['device_guid'] for d in data['members'] if d['present']}
        return members, data['replacement']

    def digest(path):
        with path.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    def detach(dev):
        sp.run(['losetup', '--detach', dev], check=True, timeout=20)
        loops.remove(dev)
        settle()


    try:
        old = loop(separate, 0)
        survivor = loop(shared, MEMBER)
        settle()
        ctl('pool', 'create', pool, '--no-mount', '--zero', '--redundancy', 'replicated=2', '--devices', old, survivor)
        mount('initial', (old, survivor))
        path = mnt / 'payload'
        with path.open('xb') as f:
            f.write(payload)
            f.flush()
            os.fsync(f.fileno())
        d = os.open(mnt, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(d)
        finally:
            os.close(d)
        initial, evidence = roster()
        assert set(initial) == {old, survivor} and evidence is None
        export()
        detach(survivor)
        detach(old)
        merged = row / 'merged.img'
        overlap = 2 * 2**20
        # Place both complete exported members into one file with 2 MiB of
        # overlap. Restore member 0's backup label after copying member 1;
        # the latter's primary label and committed payload are below that slot.
        with merged.open('x+b') as out, separate.open('rb') as a, shared.open('rb') as b:
            def copy(src, start, dst, offset, length):
                src.seek(start)
                dst.seek(offset)
                while length:
                    chunk = src.read(min(length, 1024**2))
                    assert chunk
                    dst.write(chunk)
                    length -= len(chunk)
            os.posix_fallocate(out.fileno(), 0, 2 * MEMBER)
            copy(a, 0, out, 0, MEMBER)
            copy(b, MEMBER, out, MEMBER-overlap, MEMBER)
            copy(a, MEMBER-LABEL, out, MEMBER-LABEL, LABEL)
            # The next disjoint control uses the untouched original devices.
            out.flush()
            os.fsync(out.fileno())
        first = loop(merged, 0)
        second = loop(merged, MEMBER-overlap)
        settle()
        labels = json.loads(ctl('pool', 'scan', '--devices', first, second, '--json').stdout)['devices']
        assert len(labels) == 2
        assert all(label['label_valid'] and label['pool_state'] == 'EXPORTED'
                   and label['device_count'] == 2 and label['device_health'] == 'ONLINE'
                   for label in labels), labels
        assert set(label['device_guid'].replace('-', '') for label in labels) == set(initial.values())
        pool_guid, = set(label['pool_guid'].replace('-', '') for label in labels)
        claim = Path('/run/tidefs/import') / pool_guid
        assert not claim.exists(), claim
        before = digest(merged)

        # With no owner, report overlap before the launcher prepares a mount.
        cold_mount = row / 'background-overlap'
        for paths, flags in (((first, second), ()), ((second, first), ('--read-only',))):
            proc = sp.run([cli, 'pool', 'import', pool, '--json', '--mountpoint', cold_mount,
                           *flags, '--devices', *paths],
                          env=env, text=True, capture_output=True, timeout=30)
            assert proc.returncode == 1 and not proc.stderr, proc
            report = json.loads(proc.stdout)
            assert report['ok'] is False and report['command'] == 'pool import', report
            assert 'pid' not in report and 'already_owned' not in report, report
            message = report['error']
            assert 'overlapping Pool member media ranges' in message, report
            assert all(p in message for p in paths), report
            assert not cold_mount.exists() and not claim.exists(), (cold_mount, claim)
            assert digest(merged) == before
        print('BACKGROUND-OVERLAP-REFUSED-BEFORE-MOUNT', flush=True)

        # Keep the owner on the original, disjoint members while supplying
        # the overlapping copies to the background import.
        old = loop(separate, 0)
        survivor = loop(shared, MEMBER)
        settle()
        mount('live-owner-overlap-control', (old, survivor), '--read-only')
        held = claim.read_bytes()
        exact = json.loads(ctl('pool', 'import', pool, '--json', '--read-only',
                               '--devices', old, survivor).stdout)
        assert exact['already_owned'] is True and exact['pid'] == owner.pid, exact
        for paths in ((first, second), (second, first)):
            proc = sp.run([cli, 'pool', 'import', pool, '--json', '--read-only',
                           '--devices', *paths],
                          env=env, text=True, capture_output=True, timeout=30)
            assert proc.returncode == 1 and not proc.stderr, proc
            report = json.loads(proc.stdout)
            assert report['ok'] is False and report['command'] == 'pool import', report
            assert 'overlapping Pool member media ranges' in report['error'], report
            assert all(p in report['error'] for p in paths), report
            assert not {'pid', 'already_owned', 'state'} & report.keys(), report
            assert owner.poll() is None and os.path.ismount(mnt)
            assert claim.read_bytes() == held and digest(merged) == before
        print('LIVE-OWNER-OVERLAP-REFUSED-UNCHANGED', flush=True)
        originals = (digest(separate), digest(shared))
        for args in ((), ('--devices', old, survivor)):
            live_status = json.loads(ctl('pool', 'status', pool, '--json', *args).stdout)
            assert live_status['pid'] == owner.pid, live_status
            live_check = json.loads(ctl('pool', 'integrity-check', pool, '--json', *args).stdout)
            assert live_check['pass'] is True and live_check['state_source'] == 'live-owner', live_check
        accepted = []
        for command, success_key in (('status', 'ok'), ('integrity-check', 'pass')):
            for paths in ((first, second), (second, first)):
                proc = sp.run([cli, 'pool', command, pool, '--json', '--devices', *paths],
                              env=env, text=True, capture_output=True, timeout=30)
                report = json.loads(proc.stdout)
                if proc.returncode == 0:
                    accepted.append((command, paths, {
                        key: report.get(key) for key in ('pid', 'health', 'pass', 'state_source')
                    }))
                    continue
                assert proc.returncode == 1 and not proc.stderr, proc
                assert report[success_key] is False, report
                assert 'overlapping Pool member media ranges' in report['error'], report
                assert all(p in report['error'] for p in paths), report
                assert not {'pid', 'health', 'verifier', 'state'} & report.keys(), report
                assert owner.poll() is None and os.path.ismount(mnt)
                assert claim.read_bytes() == held and digest(merged) == before
        assert not accepted, ('live inspection accepted overlapping explicit paths', accepted)
        assert path.read_bytes() == payload and (digest(separate), digest(shared)) == originals
        print('LIVE-INSPECTION-OVERLAP-REFUSED-UNCHANGED', flush=True)

        # Listing routes through the live claim after exported admission stops.
        accepted = []
        for surface in ('dataset', 'filesystem', 'volume'):
            args = (surface, 'list', '--pool', pool, '--json')
            named = json.loads(ctl(*args).stdout)
            exact = json.loads(ctl(*args, '--devices', old, survivor).stdout)
            assert named['ok'] is True and exact['ok'] is True, (named, exact)
            assert [(r['name'], r['type'], r['mountpoint']) for r in named['items']] == (
                [] if surface == 'volume' else [(pool, 'filesystem', str(mnt))]
            ), named
            assert exact['items'] == named['items'], (exact, named)
            for paths in ((first, second), (second, first)):
                proc = sp.run([cli, *args, '--devices', *paths],
                              env=env, text=True, capture_output=True, timeout=30)
                report = json.loads(proc.stdout)
                if proc.returncode == 0:
                    accepted.append((surface, paths, report.get('items')))
                    continue
                assert proc.returncode == 1 and not proc.stderr, proc
                assert report['ok'] is False and report['command'] == f'{surface} list', report
                assert 'items' not in report, report
                assert 'overlapping Pool member media ranges' in report['error'], report
                assert all(p in report['error'] for p in paths), report
        assert not accepted, ('live dataset listing accepted overlapping explicit paths', accepted)
        assert owner.poll() is None and os.path.ismount(mnt)
        assert claim.read_bytes() == held and path.read_bytes() == payload
        assert digest(merged) == before and (digest(separate), digest(shared)) == originals
        print('LIVE-DATASET-LIST-OVERLAP-REFUSED-UNCHANGED', flush=True)

        for args in ((), ('--devices', old, survivor)):
            property_row = json.loads(ctl('pool', 'get', pool, 'members.present', '--json', *args).stdout)
            assert property_row['value'] == 2, property_row
            assert 'members.present' in ctl('pool', 'list-props', pool, *args).stdout
        for paths in ((first, second), (second, first)):
            get = sp.run([cli, 'pool', 'get', pool, 'members.present', '--json', '--devices', *paths],
                         env=env, text=True, capture_output=True, timeout=30)
            assert get.returncode == 1 and not get.stderr, ('live property get accepted overlap', get)
            report = json.loads(get.stdout)
            assert report['ok'] is False and report['operation'] == 'get' and 'value' not in report, report
            message = report['error']
            assert 'overlapping Pool member media ranges' in message and all(p in message for p in paths), report
            listing = sp.run([cli, 'pool', 'list-props', pool, '--devices', *paths],
                             env=env, text=True, capture_output=True, timeout=30)
            assert listing.returncode == 1 and not listing.stdout, listing
            assert 'overlapping Pool member media ranges' in listing.stderr, listing
            assert all(p in listing.stderr for p in paths), listing
        assert owner.poll() is None and claim.read_bytes() == held
        assert digest(merged) == before and (digest(separate), digest(shared)) == originals
        print('LIVE-PROPERTY-READ-OVERLAP-REFUSED-UNCHANGED', flush=True)

        if check_block_attach:
            disk_record = Path('/run/tidefs/pools') / pool_guid / 'ublk-disk'

            # A missing volume cannot publish a disk even on a ublk-capable host.
            def attach(paths=()):
                args = ('--devices', *paths) if paths else ()
                return sp.run([cli, 'block', 'attach', f'{pool}/missing', *args],
                              env=env, text=True, capture_output=True, timeout=30)

            named = attach()
            assert named.returncode == 1 and not named.stdout, named
            assert 'live owner for imported pool' in named.stderr, named
            assert ('ublk host preflight' in named.stderr or
                    "open Pool volume 'missing'" in named.stderr), named
            exact = attach((old, survivor))
            assert (exact.returncode, exact.stdout, exact.stderr) == (1, '', named.stderr), exact

            def refuse_block_attach_overlap():
                for paths in ((first, second), (second, first)):
                    result = attach(paths)
                    assert result.returncode == 1 and not result.stdout, result
                    assert 'overlapping Pool member media ranges' in result.stderr, result
                    assert all(p in result.stderr for p in paths), result
                    assert 'live owner for imported pool' not in result.stderr, result
                    assert not disk_record.exists() and digest(merged) == before

            refuse_block_attach_overlap()
            assert owner.poll() is None and os.path.ismount(mnt)
            assert claim.read_bytes() == held and path.read_bytes() == payload
            assert (digest(separate), digest(shared)) == originals
            print('LIVE-BLOCK-ATTACH-OVERLAP-REFUSED-UNCHANGED', flush=True)
        held_inode = claim.stat().st_ino
        for flags, paths in (((), (first, second)), (('--force',), (second, first))):
            proc = sp.run([cli, 'pool', 'export', pool, *flags, '--devices', *paths],
                          env=env, text=True, capture_output=True, timeout=30)
            print('LIVE-EXPORT-OVERLAP', flags, proc.returncode, proc.stdout.strip(),
                  proc.stderr.strip(), 'mounted=', os.path.ismount(mnt), flush=True)
            assert proc.returncode == 1 and not proc.stdout, proc
            assert 'overlapping Pool member media ranges' in proc.stderr, proc
            assert all(p in proc.stderr for p in paths), proc
            assert owner.poll() is None and os.path.ismount(mnt)
            assert claim.stat().st_ino == held_inode and claim.read_bytes() == held
            assert path.read_bytes() == payload
            assert (digest(separate), digest(shared), digest(merged)) == (*originals, before)
        export('--devices', old, survivor)
        assert not claim.exists(), claim
        print('LIVE-EXPORT-OVERLAP-REFUSED-UNCHANGED', flush=True)
        if check_block_attach:
            refuse_block_attach_overlap()
            assert not claim.exists(), claim
            print('OFFLINE-BLOCK-ATTACH-OVERLAP-REFUSED-UNCHANGED', flush=True)

        mount('live-snapshot-overlap-control', (old, survivor))
        ctl('snapshot', 'create', pool + '@retained')
        assert "snapshot 'retained'" in ctl('snapshot', 'list', pool,
                                            '--devices', old, survivor).stdout
        assert 'holds=0' in ctl('snapshot', 'holds', pool, 'retained').stdout
        held = claim.read_bytes()
        held_inode = claim.stat().st_ino
        originals = (digest(separate), digest(shared))
        for paths in ((first, second), (second, first)):
            for command, args in (('list', ()), ('hold', ('retained',))):
                proc = sp.run([cli, 'snapshot', command, pool, *args, '--devices', *paths],
                              env=env, text=True, capture_output=True, timeout=30)
                assert proc.returncode == 1 and not proc.stdout, (command, proc)
                assert 'overlapping Pool member media ranges' in proc.stderr, proc
                assert all(p in proc.stderr for p in paths), proc
        assert owner.poll() is None and os.path.ismount(mnt)
        assert claim.stat().st_ino == held_inode and claim.read_bytes() == held
        # A witness read through the writable mount can update atime.
        assert (digest(separate), digest(shared), digest(merged)) == (*originals, before)
        assert path.read_bytes() == payload
        assert 'holds=0' in ctl('snapshot', 'holds', pool, 'retained').stdout
        assert 'holds=1' in ctl('snapshot', 'hold', pool, 'retained',
                                '--devices', old, survivor).stdout
        export('--devices', old, survivor)
        assert 'holds=1' in ctl('snapshot', 'holds', pool, 'retained',
                                '--devices', old, survivor).stdout
        assert not claim.exists(), claim
        print('LIVE-SNAPSHOT-OVERLAP-REFUSED-UNCHANGED', flush=True)

        mount('live-dataset-operations', (old, survivor))
        held_inode, held = claim.stat().st_ino, claim.read_bytes()
        get = ('filesystem', 'get', pool, 'access.atime', '--json')
        named = json.loads(ctl(*get).stdout)
        exact = json.loads(ctl(*get, '--devices', old, survivor).stdout)
        assert named == exact and exact['value'] is True, (named, exact)
        listing = ('volume', 'list', '--pool', pool, '--json')
        assert json.loads(ctl(*listing).stdout)['items'] == []
        accepted = []
        for index, paths in enumerate(((first, second), (second, first))):
            target = f'{pool}/overlap-{index}'
            create = ('volume', 'create', target, '--size', '1MiB', '--json')
            for args, surface in ((get, 'filesystem get'), (create, 'volume create')):
                proc = sp.run([cli, *args, '--devices', *paths],
                              env=env, text=True, capture_output=True, timeout=30)
                report = json.loads(proc.stdout)
                if proc.returncode == 0:
                    accepted.append((surface, paths, report))
                    continue
                assert proc.returncode == 1 and not proc.stderr, proc
                assert report['ok'] is False and report['command'] == surface, report
                assert 'overlapping Pool member media ranges' in report['error'], report
                assert all(p in report['error'] for p in paths), report
        assert not accepted, ('live dataset operation accepted overlapping members', accepted)
        assert owner.poll() is None and os.path.ismount(mnt)
        assert claim.stat().st_ino == held_inode and claim.read_bytes() == held
        assert path.read_bytes() == payload
        assert digest(merged) == before
        assert json.loads(ctl(*listing).stdout)['items'] == []
        target = f'{pool}/overlap-0'
        control = json.loads(ctl('volume', 'create', target, '--size', '1MiB', '--json',
                                 '--devices', old, survivor).stdout)
        assert control['ok'] is True and control['size'] == 2**20, control
        export('--devices', old, survivor)
        assert not claim.exists(), claim
        capacity = json.loads(ctl('volume', 'get', target, 'space.capacity', '--json',
                                  '--devices', old, survivor).stdout)
        assert capacity['value'] == 2**20 and not claim.exists(), capacity
        print('LIVE-DATASET-OPERATIONS-OVERLAP-REFUSED-UNCHANGED', flush=True)

        mount('writable-property-overlap-control', (old, survivor))
        held = claim.read_bytes()
        prop = 'perf.write-workers'
        configured = json.loads(ctl('pool', 'get', pool, prop, '--json').stdout)
        originals = (digest(separate), digest(shared))
        for paths in ((first, second), (second, first)):
            update = sp.run([cli, 'pool', 'set', pool, f'{prop}=3', '--devices', *paths],
                            env=env, text=True, capture_output=True, timeout=30)
            assert update.returncode == 1 and not update.stdout, ('live property set accepted overlap', update)
            assert 'overlapping Pool member media ranges' in update.stderr, update
            assert all(p in update.stderr for p in paths), update
        assert json.loads(ctl('pool', 'get', pool, prop, '--json').stdout) == configured
        assert owner.poll() is None and claim.read_bytes() == held
        assert digest(merged) == before and (digest(separate), digest(shared)) == originals
        ctl('pool', 'set', pool, f'{prop}=3', '--devices', old, survivor)
        assert json.loads(ctl('pool', 'get', pool, prop, '--json').stdout)['value'] == 3
        print('LIVE-PROPERTY-SET-OVERLAP-REFUSED-UNCHANGED', flush=True)
        export('--devices', old, survivor)
        assert not claim.exists(), claim
        detach(survivor)
        detach(old)

        # The earlier successful mount left an empty runtime directory.
        # Remove it so a failed import cannot hide creation behind that state.
        runtime = Path('/run/tidefs/pools') / pool_guid
        runtime.rmdir()
        for phase, paths, flags in (
            ('writable-overlap', (first, second), ()),
            ('read-only-overlap', (second, first), ('--read-only',)),
        ):
            mount(phase, paths, *flags, refuse_overlap=True)
            assert not runtime.exists(), f'{phase}: overlapping members created {runtime}'
            assert not claim.exists(), claim
            after = digest(merged)
            assert after == before, (phase, before, after)
            print(f'{phase}: unchanged SHA-256 {after}', flush=True)
        for command, paths, flags in (
            ('export', (first, second), ('--force',)),
            ('destroy', (second, first), ('--force', '--confirm-uuid', pool_guid, '--json')),
            ('destroy', (first, second), ('--force', '--confirm-uuid', pool_guid, '--zero-superblock', '--json')),
        ):
            proc = sp.run([cli, 'pool', command, pool, *flags, '--devices', *paths],
                          env=env, text=True, capture_output=True, timeout=30)
            if command == 'destroy':
                report = json.loads(proc.stdout)
                assert report['ok'] is False, report
                message = report['error']
            else:
                message = proc.stderr
            assert proc.returncode == 1 and 'overlapping Pool member media ranges' in message, proc
            assert all(p in message for p in paths), proc
            assert not claim.exists(), claim
            assert digest(merged) == before
            print(f'OFFLINE-REFUSED-UNCHANGED {command} {flags}', flush=True)
        for command, paths, success_key in (
            (('pool', 'status', pool), (second, first), 'ok'),
            (('dataset', 'list', '--pool', pool), (second, first), 'ok'),
            (('pool', 'integrity-check', pool), (first, second), 'pass'),
        ):
            proc = sp.run([cli, *command, '--json', '--devices', *paths],
                          env=env, text=True, capture_output=True, timeout=30)
            assert proc.returncode == 1, proc
            report = json.loads(proc.stdout)
            assert report[success_key] is False, report
            assert 'items' not in report and 'health' not in report, report
            message = report['error']
            assert 'overlapping Pool member media ranges' in message, report
            assert all(p in message for p in paths), report
            assert not claim.exists(), claim
            assert digest(merged) == before
            print(f'OFFLINE-INSPECTION-REFUSED-UNCHANGED {command[:2]}', flush=True)
        detach(second)
        detach(first)

        # Put the original, unmodified members next to each other on that
        # same backing inode. Both distinct identities must be admitted.
        with merged.open('r+b') as out, separate.open('rb') as a, shared.open('rb') as b:
            copy(a, 0, out, 0, MEMBER)
            copy(b, MEMBER, out, MEMBER, MEMBER)
            out.flush()
            os.fsync(out.fileno())
        first, second = loop(merged, 0), loop(merged, MEMBER)
        settle()
        for phase, flags in (('adjacent', ()), ('cold-adjacent', ('--read-only',))):
            mount(phase, (first, second), *flags)
            assert path.read_bytes() == payload
            assert set(roster()[0].values()) == set(initial.values())
            export()
            assert not claim.exists(), claim
        print('ADJACENT-EXACT', flush=True)
        receipt = json.loads(ctl('pool', 'import', pool, '--json', '--read-only',
                                 '--mountpoint', mnt, '--devices', second, first).stdout)
        try:
            assert receipt['already_owned'] is False and receipt['read_only'] is True, receipt
            assert path.read_bytes() == payload
        finally:
            ctl('pool', 'export', pool)
        assert not claim.exists() and not os.path.ismount(mnt)
        print('BACKGROUND-ADJACENT-EXACT', flush=True)
        before_inspection = digest(merged)
        for paths, health in (((second, first), 'ONLINE'), ((first,), 'DEGRADED')):
            status = json.loads(ctl('pool', 'status', pool, '--json', '--devices', *paths).stdout)
            assert status['pool_name'] == pool and status['state'] == 'EXPORTED', status
            assert status['health'] == health and status['device_count'] == 2, status
            assert not claim.exists() and digest(merged) == before_inspection
        catalog = json.loads(ctl('dataset', 'list', '--pool', pool, '--json',
                                 '--devices', second, first).stdout)
        assert catalog['ok'] is True, catalog
        assert sorted((r['name'], r['type'], r['mountpoint']) for r in catalog['items']) == [
            (pool, 'filesystem', None),
            (target, 'volume', None),
            (pool + '/root@retained', 'snapshot', None),
        ], catalog
        assert not claim.exists() and digest(merged) == before_inspection
        check = json.loads(ctl('pool', 'integrity-check', pool, '--json',
                               '--devices', first, second).stdout)
        assert check['pass'] is True and check['device_count'] == 2, check
        assert not claim.exists() and digest(merged) == before_inspection
        print('OFFLINE-INSPECTION-ADJACENT-EXACT', flush=True)
        ctl('pool', 'export', pool, '--force', '--devices', second, first)
        assert not claim.exists(), claim
        before_destroy = digest(merged)
        result = ctl('pool', 'destroy', pool, '--force', '--confirm-uuid', pool_guid,
                     '--zero-superblock', '--json',
                     '--devices', first, second)
        report = json.loads(result.stdout)
        assert report['ok'] is True and report['redundant_label_areas_zeroed'] is True
        assert report['media_privacy_claimed'] is False and not claim.exists()
        assert digest(merged) != before_destroy
        with merged.open('rb') as f:
            for offset in (0, MEMBER - LABEL, MEMBER, 2 * MEMBER - LABEL):
                f.seek(offset)
                assert f.read(LABEL) == bytes(LABEL)
        print('OFFLINE-ADJACENT-EXACT', flush=True)
    finally:
        if owner is not None and owner.poll() is None:
            try:
                if os.path.ismount(mnt):
                    export()
                else:
                    owner.kill()
                    owner.wait(timeout=10)
            except Exception as e:
                print('CLEANUP-EXPORT-ERROR', repr(e), flush=True)
                owner.kill()
                owner.wait(timeout=10)
        if os.path.ismount(mnt):
            sp.run(['fusermount3', '-u', mnt], check=True, timeout=8)
        for dev in reversed(loops):
            sp.run(['losetup', '--detach', dev], check=True, timeout=20)
        settle()
        for img in row.glob('*.img'):
            assert not sp.check_output(['losetup', '-j', img], text=True, timeout=8).strip(), img
        print('IMPORT-MEDIA-CLEAN', flush=True)


test(root)
print('LOOP-IMPORT-OVERLAP-PASS', flush=True)
