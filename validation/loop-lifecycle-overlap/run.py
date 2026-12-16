# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import fcntl
import hashlib
import json
import os
import re
import secrets
import signal
import struct
import subprocess as sp
import time
from pathlib import Path

CASES = {
    f'{kind}-{alias}': (kind, alias)
    for kind, alias in (
        ('replace', 'survivor'), ('replace', 'predecessor'), ('rebuild', 'survivor'),
        ('replace', 'adjacent'), ('rebuild', 'adjacent'), ('rebuild', 'resume'),
    )
}
parser = argparse.ArgumentParser(description='Exercise device lifecycle on Linux loop media.')
parser.add_argument('cli', type=Path, help='installed tidefsctl')
parser.add_argument('scratch', type=Path, help='empty private directory owned by the caller')
parser.add_argument('--case', choices=CASES, help='run only this case for diagnosis')
parser.add_argument('--with-ublk', action='store_true', help='also require active block exclusion')
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
root = args.scratch.resolve(strict=True)
if not root.is_dir() or root.stat().st_uid != os.geteuid() or root.stat().st_mode & 0o077 or any(root.iterdir()):
    raise SystemExit("scratch directory must be empty, private, and owned by the caller")

MEMBER = 96 * 2**20
LABEL = 256 * 2**10
STORE = 270336
payload = hashlib.shake_256(b'overlapping-member-range').digest(131072 + 313)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('LD_PRELOAD', None)
if args.with_ublk and not Path('/dev/ublk-control').exists():
    raise SystemExit('--with-ublk requires the real Linux ublk control device')


def settle():
    sp.run(['udevadm', 'settle'], check=True, timeout=30)


def mount_id(path):
    # Read the kernel inventory without sending another request to the carrier.
    escaped = str(path).replace('\\', r'\134').replace(' ', r'\040').replace('\t', r'\011').replace('\n', r'\012')
    rows = (line.split() for line in Path('/proc/self/mountinfo').read_text().splitlines())
    ids = [row[0] for row in rows if row[4] == escaped]
    assert len(ids) <= 1, (path, ids)
    return ids[0] if ids else None


def test(kind, alias):
    case = f"{kind}-{alias}"
    row = root / case
    row.mkdir(mode=0o700)
    pool = 's4alias' + secrets.token_hex(5)
    separate, shared, mnt = (row / n for n in ('separate.img', 'shared.img', 'mnt'))
    old_img, survivor_img = (shared, separate) if alias == 'predecessor' else (separate, shared)
    mnt.mkdir(mode=0o700)
    for path, size in ((separate, MEMBER), (shared, 2 * MEMBER)):
        with path.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, size)
    loops, owner = [], None

    def loop(path, offset, locator=None):
        command = ['losetup', '--offset', str(offset), '--sizelimit', str(MEMBER)]
        if locator is None:
            dev = sp.check_output([*command, '--show', '--find', path], text=True, timeout=20).strip()
        else:
            sp.run([*command, locator, path], check=True, timeout=20)
            dev = locator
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

    def ctl(*a, success=True, timeout=60):
        p = sp.run([cli, *map(str, a)], text=True, capture_output=True, env=env, timeout=timeout)
        print('CTL', a[:3], p.returncode, p.stdout.strip(), p.stderr.strip(), flush=True)
        if success is not None:
            assert (p.returncode == 0) == success, p
        return p

    def mount(phase, paths, *flags, owner_env=env):
        nonlocal owner
        assert owner is None and not os.path.ismount(mnt)
        log = row / (phase + '.log')
        with log.open('xb') as f:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mnt,
                              *flags, '--devices', *paths],
                             stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT, env=owner_env)
        stop = time.monotonic() + 15
        while not os.path.ismount(mnt) and owner.poll() is None and time.monotonic() < stop:
            time.sleep(.025)
        assert os.path.ismount(mnt) and owner.poll() is None, (phase, log.read_text())
        typ, opts = sp.check_output(['findmnt','-n','-o','FSTYPE,OPTIONS','-M',mnt],text=True,timeout=6).split()
        assert typ == 'fuse' and ('ro' if '--read-only' in flags else 'rw') in opts.split(',')

    def export():
        nonlocal owner
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=12) == 0 and not os.path.ismount(mnt)
        owner = None

    def unmount(dataset, path):
        original = mount_id(path)
        assert original is not None, path
        deadline = time.monotonic() + 3
        retries = 0
        while True:
            reply = ctl('filesystem', 'umount', dataset, '--json', success=None)
            result = json.loads(reply.stdout)
            if reply.returncode == 0:
                assert result.get('ok') is True and result.get('operation') == 'unmount', reply
                assert result.get('dataset') == dataset and mount_id(path) is None, reply
                if retries:
                    print(f'{dataset}: unmount admission retried {retries} times', flush=True)
                return
            # No retry after an uncertain or partly completed teardown.
            assert reply.returncode == 1 and result.get('ok') is False, reply
            assert result.get('kind') == 'owner_busy' and result.get('retryable') is True, reply
            assert result.get('command') == 'filesystem' and result.get('operation') == 'unmount', reply
            assert mount_id(path) == original and owner.poll() is None, reply
            assert time.monotonic() < deadline, reply
            retries += 1
            time.sleep(.025)

    def roster():
        data = json.loads(ctl('device', 'status', pool, '--json').stdout)
        members = {d['runtime_locator']: d['device_guid'] for d in data['members'] if d['present']}
        return members, data['replacement']

    def live_status(timeout):
        reply = ctl('pool', 'status', pool, '--json', success=None, timeout=timeout)
        status = json.loads(reply.stdout)
        assert status.get('source_classification') == 'source:live-owner', reply
        if reply.returncode == 0:
            return status
        # Busy is a refusal, not a status snapshot. Never use its contents as facts.
        assert (reply.returncode == 1 and status.get('kind') == 'owner_busy'
                and status.get('retryable') is True
                and status.get('owner_required') is True
                and status.get('owner_response') == 'refused'
                and status.get('status_facts_accepted') is False), reply
        return None

    def wait_live_status():
        stop = time.monotonic() + 10
        while owner.poll() is None and (remaining := stop - time.monotonic()) > 0:
            status = live_status(remaining)
            if status is not None:
                return status
            time.sleep(.05)
        raise AssertionError('live Pool owner did not serve status within ten seconds')

    def check_ublk(create, action):
        volume = f'{pool}/volume'
        if create:
            ctl('volume', 'create', volume, '--size', 8 * 2**20)
        log = row / ('ublk-seed.log' if create else 'ublk-reopen.log')
        with log.open('xb') as f:
            client = sp.Popen([cli, 'vol', 'attach', volume], stdin=sp.DEVNULL,
                              stdout=f, stderr=sp.STDOUT, env=env)
        try:
            disk = None
            stop = time.monotonic() + 10
            while client.poll() is None and (remaining := stop - time.monotonic()) > 0:
                status = live_status(remaining)
                if status is not None:
                    disk = next((Path(a['device']) for a in status['block_attachments']
                                 if a['volume'] == 'volume' and a['device']), None)
                    if disk is not None and disk.is_block_device():
                        break
                time.sleep(.05)
            else:
                raise AssertionError(f'vol attach did not serve a real block device: {log.read_text()}')
            action(disk)
        finally:
            try:
                ctl('vol', 'detach', volume)
                assert client.wait(timeout=8) == 0
            finally:
                if client.poll() is None:
                    client.terminate()
                    client.wait(timeout=8)
        assert not disk.exists()

    def digest(path):
        with path.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    def member_digests():
        return digest(separate), digest(shared)

    def refusal_baseline():
        # Two back-to-back scans can fit between owner maintenance ticks.
        # Space the complete baseline scans by more than the mounted reclaim
        # interval, without delaying the command after the accepted scan.
        deadline = time.monotonic() + 10
        previous = member_digests()
        while owner.poll() is None and time.monotonic() < deadline:
            time.sleep(.6)
            current = member_digests()
            if current == previous and owner.poll() is None:
                return current
            previous = current
        raise AssertionError('live member images did not settle before the refusal check')

    def detach(dev):
        sp.run(['losetup', '--detach', dev], check=True, timeout=20)
        loops.remove(dev)
        settle()

    def start_interrupted_rebuild(old_guid, candidate):
        nonlocal owner
        cut, ready = row / 'cut.so', row / 'cut.ready'
        source = Path(__file__).resolve().parents[1] / 'missing-mirror-rebuild' / 'cut.c'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC',
                '-shared', '-o', cut, source, '-ldl'], check=True, timeout=20, env=env)
        mount('interrupted', (survivor,), *flags, owner_env=dict(
            env, LD_PRELOAD=str(cut), TIDEFS_TEST_CUT_MODE='blank',
            TIDEFS_TEST_CUT_CANDIDATE=candidate, TIDEFS_TEST_CUT_READY=str(ready)))
        with (row / 'interrupted-command.log').open('xb') as log:
            req = sp.Popen([cli, 'device', 'rebuild', pool, old_guid, candidate, '--json'],
                           stdout=log, stderr=sp.STDOUT, env=env)
            try:
                status = Path(f'/proc/{owner.pid}/status')
                deadline = time.monotonic() + 15
                while req.poll() is None and owner.poll() is None and time.monotonic() < deadline:
                    if ready.exists() and next(line for line in status.read_text().splitlines()
                                               if line.startswith('State:')).split()[1] == 'T':
                        break
                    time.sleep(.025)
                else:
                    raise AssertionError('owner did not stop before candidate initialization')
                owner.kill()
                assert owner.wait(timeout=12) == -signal.SIGKILL
                owner = None
                assert req.wait(timeout=10) != 0, 'interrupted rebuild acknowledged'
            finally:
                if req.poll() is None:
                    req.kill()
                    req.wait(timeout=8)
        sp.run(['fusermount3', '-u', mnt], check=True, timeout=8)
        assert not os.path.ismount(mnt)

    try:
        old = loop(old_img, MEMBER if old_img == shared else 0)
        survivor = loop(survivor_img, MEMBER if survivor_img == shared else 0)
        settle()
        ctl('pool', 'create', pool, '--no-mount', '--zero', '--redundancy', 'replicated=2', '--devices', old, survivor)
        mount('initial', (old, survivor))
        path = mnt / 'payload'
        with path.open('xb') as f:
            f.write(payload)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(mnt, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        assert path.read_bytes() == payload
        initial, evidence = roster()
        assert set(initial) == {old, survivor} and evidence is None
        export()
        if kind == 'rebuild':
            detach(old)
            assert not sp.check_output(['losetup', '-j', old_img], text=True, timeout=8).strip()
            current = (survivor,)
            flags = ('--read-only', '--rebuild-only')
        else:
            current = (old, survivor)
            flags = ()
        resuming = alias == 'resume'
        adjacent = alias == 'adjacent'
        offset = 0 if adjacent else LABEL
        if resuming:
            # Use a disjoint mapping first; after the owner has died, preserve
            # its durable locator but present overlapping media at that path.
            assert kind == 'rebuild'
            candidate = loop(shared, 0)
            settle()
            with shared.open('rb') as f:
                before_candidate = hashlib.sha256(f.read(MEMBER)).digest()
            start_interrupted_rebuild(initial[old], candidate)
            with shared.open('rb') as f:
                assert hashlib.sha256(f.read(MEMBER)).digest() == before_candidate
            detach(candidate)
            loop(shared, offset, candidate)
            settle()
        mount('operation', current, *flags)
        assert path.read_bytes() == payload
        present_before, evidence = roster()
        assert present_before == {dev: initial[dev] for dev in current}
        if resuming:
            assert evidence['new_device_path'] == candidate and evidence['complete'] is False, evidence
        else:
            assert evidence is None
            candidate = loop(shared, offset)
            settle()
        # The candidate Store scan ends before the overlapping trailing label.
        # This is not a guard failure caused by filling the candidate's log.
        with shared.open('rb') as f:
            f.seek(offset + STORE)
            remaining = MEMBER - LABEL - STORE
            while remaining:
                count = min(remaining, 2**20)
                assert f.read(count) == bytes(count), 'candidate Store scan is not blank'
                remaining -= count
        target = old if kind == 'replace' else initial[old]
        if adjacent and kind == 'replace':
            pid = owner.pid
            def refuse_without_writable_root():
                before = refusal_baseline()
                refused = ctl('device', kind, pool, target, candidate, '--json', success=False)
                report = json.loads(refused.stdout)
                assert report.get('owner_required') is True, report
                assert 'replacement needs the live writable root' in report.get('error', ''), report
                assert member_digests() == before
                assert roster() == (present_before, evidence)
                status = wait_live_status()
                assert owner.poll() is None and status['pid'] == pid, status

            unmount(pool, mnt)
            assert not os.path.ismount(mnt)
            refuse_without_writable_root()
            ctl('filesystem', 'mount', pool, mnt, '--read-only')
            opts = sp.check_output(['findmnt', '-n', '-o', 'OPTIONS', '-M', mnt], text=True, timeout=6)
            assert 'ro' in opts.strip().split(',') and path.read_bytes() == payload
            refuse_without_writable_root()
            unmount(pool, mnt)
            ctl('filesystem', 'mount', pool, mnt)
            assert os.path.ismount(mnt) and path.read_bytes() == payload
            cover = row / 'cover'
            cover.mkdir(mode=0o700)
            sp.run(['mount', '--bind', cover, mnt], check=True, timeout=8)
            try:
                assert not path.exists(), 'bind mount did not cover the registered root'
                refuse_without_writable_root()
            finally:
                sp.run(['umount', mnt], check=True, timeout=8)
            assert os.path.ismount(mnt) and path.read_bytes() == payload
            print('LOOP-LIFECYCLE-ROOT-CARRIER-REFUSALS-UNCHANGED', flush=True)

            child = f'{pool}/child'
            child_mnt = row / 'child-mnt'
            child_mnt.mkdir(mode=0o700)
            ctl('filesystem', 'create', child, '--no-mount')
            ctl('filesystem', 'mount', child, child_mnt)
            assert os.path.ismount(mnt) and os.path.ismount(child_mnt)
            guard = child_mnt / 'guard'
            guard_bytes = hashlib.shake_256(b'topology sibling').digest(4099)
            with guard.open('xb') as f:
                f.write(guard_bytes)
                f.flush()
                os.fsync(f.fileno())
            with_dir = os.open(child_mnt, os.O_DIRECTORY | os.O_RDONLY)
            try:
                os.fsync(with_dir)
            finally:
                os.close(with_dir)
            before = refusal_baseline()
            try:
                refused = ctl('device', kind, pool, target, candidate, '--json', success=False)
                report = json.loads(refused.stdout)
                assert report.get('owner_required') is True, report
                assert 'require a single filesystem mount' in report.get('error', ''), report
                after = member_digests()
                assert before == after, (before, after)
                assert roster() == (present_before, evidence)
                assert path.read_bytes() == payload and guard.read_bytes() == guard_bytes
                assert os.path.ismount(mnt) and os.path.ismount(child_mnt)
            finally:
                unmount(child, child_mnt)
            assert not os.path.ismount(child_mnt) and os.path.ismount(mnt)
            status = wait_live_status()
            assert owner.poll() is None and status['pid'] == pid, status
            assert roster() == (present_before, evidence)
            print('LOOP-LIFECYCLE-SIBLING-REFUSED-UNCHANGED', flush=True)
            if args.with_ublk:
                block_bytes = hashlib.shake_256(b'topology block sibling').digest(4096)

                def refuse_with_block(disk):
                    with disk.open('r+b', buffering=0) as f:
                        assert f.write(block_bytes) == len(block_bytes)
                        os.fsync(f.fileno())
                        before = refusal_baseline()
                        refused = ctl('device', kind, pool, target, candidate, '--json', success=False)
                        report = json.loads(refused.stdout)
                        assert report.get('owner_required') is True, report
                        assert 'requires all block attachments to be closed cleanly' in report.get('error', ''), report
                        assert member_digests() == before
                        assert roster() == (present_before, evidence)
                        assert path.read_bytes() == payload
                        f.seek(0)
                        assert f.read(len(block_bytes)) == block_bytes

                check_ublk(True, refuse_with_block)
                print('LOOP-LIFECYCLE-UBLK-REFUSED-UNCHANGED', flush=True)
        before = member_digests() if adjacent else refusal_baseline()
        p = ctl('device', kind, pool, target, candidate, '--json', success=None)
        after = member_digests()
        print(f'{case} exit={p.returncode} sha256_before={before} sha256_after={after}', flush=True)
        if adjacent:
            assert p.returncode == 0, p
            result = json.loads(p.stdout)
            assert result['status'] == 'completed' and result['topology_committed'] is True, result
            current = (candidate, survivor)
            assert roster()[0] == {survivor: initial[survivor], candidate: result['new_device_guid']}
        else:
            assert p.returncode != 0 and before == after, p
            result = json.loads(p.stdout)
            assert result.get('status') == 'refused' and result.get('topology_committed') is False, (
                'expected device admission refusal, not an owner or CLI error', result)
            protected = old if alias == 'predecessor' else survivor
            assert f'overlapping media ranges with {protected}' in result['message'], result
            assert roster() == (present_before, evidence)
        assert path.read_bytes() == payload
        export()
        if resuming:
            detach(candidate)
            loop(shared, 0, candidate)
            settle()
            mount('restored', current, *flags)
            assert roster() == (present_before, evidence)
            result = json.loads(ctl('device', kind, pool, target, candidate, '--json').stdout)
            assert result['status'] == 'completed' and result['topology_committed'] is True, result
            assert result['new_device_guid'] == evidence['new_device_guid']
            current = (candidate, survivor)
            assert path.read_bytes() == payload
            export()
        cold_flags = ('--read-only', '--rebuild-only') if kind == 'rebuild' and not (adjacent or resuming) else ('--read-only',)
        mount('cold', current, *cold_flags)
        assert path.read_bytes() == payload
        if adjacent or resuming:
            assert roster()[0] == {survivor: initial[survivor], candidate: result['new_device_guid']}
        else:
            assert roster() == (present_before, None)
        export()
        if adjacent and kind == 'replace' and args.with_ublk:
            mount('cold-block', current)

            def verify_block(disk):
                with disk.open('rb', buffering=0) as f:
                    assert f.read(len(block_bytes)) == block_bytes

            check_ublk(False, verify_block)
            assert path.read_bytes() == payload
            export()
            print('LOOP-LIFECYCLE-UBLK-COLD-EXACT', flush=True)
    finally:
        if owner is not None and owner.poll() is None:
            try:
                export()
            except Exception as e:
                print('CLEANUP-EXPORT-ERROR',repr(e),flush=True)
                owner.kill()
                owner.wait(timeout=10)
        if os.path.ismount(mnt):
            sp.run(['fusermount3', '-u', mnt], check=True, timeout=8)
        for dev in reversed(loops):
            sp.run(['losetup', '--detach', dev], check=True, timeout=20)
        settle()
        for img in separate, shared:
            assert not sp.check_output(['losetup', '-j', img], text=True, timeout=8).strip(), img
        print(f'CLEAN {case}', flush=True)

    print(f'LOOP-LIFECYCLE-{case.upper()}-PASS', flush=True)


if args.case:
    test(*CASES[args.case])
else:
    for kind, alias in CASES.values():
        test(kind, alias)
    print('LOOP-LIFECYCLE-OVERLAP-PASS', flush=True)
