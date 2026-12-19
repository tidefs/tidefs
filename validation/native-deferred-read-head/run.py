# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run one deferred-read causal cut against fresh member files in an isolated Linux guest."""
import contextlib
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import subprocess as sp
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

if not __debug__:
    raise SystemExit('run this fixture with Python assertions enabled')
base, scratch = map(lambda arg: Path(arg).resolve(strict=True), sys.argv[1:3])
case = sys.argv[3]
assert case in ('control', 'retry', 'conflict')
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert scratch.is_mount() and scratch != Path('/')
assert Path('/run').is_mount() and not any(Path('/run/tidefs').iterdir())
assert 'TIDEFS_ROOT_AUTHENTICATION_KEY_HEX' in os.environ
cli = base / 'trial'


def command(*args):
    result = sp.run(args, capture_output=True, text=True, timeout=25)
    if result.returncode:
        raise RuntimeError(f'{args}: {result.stderr}')
    return result.stdout.strip()


def stop(child):
    if child is not None and child.poll() is None:
        child.kill()
        child.wait(timeout=10)


def wait(test, child):
    limit = time.monotonic() + 15
    while not test():
        assert time.monotonic() < limit and child.poll() is None
        time.sleep(.015)


def payload(index, version):
    return hashlib.shake_256(f'native-mixed:{index}:{version}'.encode()).digest(131072)


class Pool:
    def __init__(self, path, index):
        self.path = path
        self.path.mkdir()
        self.name = f'qamixed{secrets.token_hex(5)}'
        self.mountpoint = path / 'mount'
        self.mountpoint.mkdir()
        self.member = path / 'member'
        self.owner = None
        self.log = path / 'owner.log'
        self.start_bytes = payload(index, 'seed')
        self.clean = payload(index, 'clean')
        self.guard = payload(index, 'guard')
        self.edit = payload(index, 'edit')

    def create(self):
        with self.member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 512 << 20)
            os.fsync(f.fileno())
        command(cli, 'pool', 'create', self.name, '--no-mount', '--file-devices', '--zero', '--devices', self.member)
        self.start()
        for name, body in [('data', self.start_bytes), ('clean', self.clean), ('guard', self.guard)]:
            with (self.mountpoint / name).open('xb', buffering=0) as writer:
                assert writer.write(body) == len(body)
                os.fsync(writer.fileno())
        fd = os.open(self.mountpoint, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        self.close_mount()

    def start(self, readonly=False, service=None):
        env = os.environ.copy()
        if service:
            env.update(TIDEFS_QA_NATIVE_CONTENT_FSYNC='1', TIDEFS_QA_HOST_WRITE_BATCH=str(service),
                       TIDEFS_QA_HOSTED_READ=str(service), TIDEFS_QA_NATIVE_ORDINARY_READ='1',
                       TIDEFS_QA_NATIVE_ORDINARY_READ_PAIR='1', TIDEFS_QA_NATIVE_ATTRIBUTION='1')
            if self.path.name == '0':
                env.update(LD_PRELOAD=str(base / 'hold.so'), QA_FUSE_INTAKE=str(self.path.parent / 'fuse-intake'))
        ro = ['--read-only'] if readonly else []
        with self.log.open('ab') as log:
            self.owner = sp.Popen([cli, 'pool', 'import', self.name, '--foreground', '--exit-on-unmount',
                '--mountpoint', self.mountpoint, '--coherency', 'strict', '--options', 'noatime',
                *ro, '--devices', self.member], env=env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        wait(self.mountpoint.is_mount, self.owner)
        assert self.mountpoint.is_mount()

    def close_mount(self):
        command('umount', '--no-canonicalize', self.mountpoint)
        assert self.owner.wait(timeout=20) == 0, self.log.read_text()
        self.owner = None
        assert not self.mountpoint.is_mount()

    def verify(self, current):
        assert (self.mountpoint / 'data').read_bytes() == current
        assert (self.mountpoint / 'clean').read_bytes() == self.clean
        assert (self.mountpoint / 'guard').read_bytes() == self.guard

    def cleanup(self):
        try:
            if self.mountpoint.is_mount():
                command('umount', '--lazy', '--no-canonicalize', self.mountpoint)
        finally:
            stop(self.owner)


def selector_images(pool):
    with pool.member.open('rb', buffering=0) as member:
        return tuple(os.pread(member.fileno(), 216, off) for off in (282624, 286720, 290816))


def deferred_read(pools, reader, root):
    a, b = pools
    trace = root / 'read-trace'
    intake = root / 'fuse-intake'
    first, second = [root / name for name in ('interrupt-hold', 'second-hold')]

    def rows(path):
        return [r.split() for r in path.read_text().splitlines()] if path.exists() else []

    def read_at(fd, offset):
        with mmap.mmap(-1, 4096) as page:
            assert os.preadv(fd, [page], offset) == 4096
            return page[:]

    with contextlib.ExitStack() as stack, ThreadPoolExecutor(max_workers=5) as jobs:
        def open_observed(pool, name, expected, peer):
            # Clean-view registration is optional at OPEN. Retry only fresh
            # OPENs before the cut; never accept an inline READ as evidence.
            for attempt in range(4):
                fd = os.open(pool.mountpoint / name, os.O_RDONLY | os.O_DIRECT)
                n = len(rows(trace))
                admitted = False
                try:
                    assert read_at(fd, 0) == expected[:4096]
                    plan = rows(trace)[n:]
                    if plan:
                        assert len(plan) == 4 and int(plan[2][3]) > 128 * 1024, plan
                        assert all(r[-1] == str(int(peer)) for r in plan), plan
                        stack.callback(os.close, fd)
                        admitted = True
                        return fd, [r[2:] for r in plan]
                finally:
                    if not admitted:
                        os.close(fd)
                print(f'OPEN_DECLINED {pool.path.name}/{name} attempt={attempt + 1}', flush=True)
                time.sleep(.05)
            raise AssertionError(f'no shared READ on {pool.path.name}/{name}')

        clean, p_clean = open_observed(a, 'clean', a.clean, False)
        guard, p_guard = open_observed(a, 'guard', a.guard, False)
        peer, p_peer = open_observed(b, 'clean', b.clean, True)
        plans = [p_clean, p_guard, p_peer]
        dirty = None
        if case == 'conflict':
            dirty = stack.enter_context((a.mountpoint / 'data').open('r+b', buffering=0))
            assert dirty.write(a.edit) == len(a.edit)
        before = [selector_images(p) for p in pools]
        mark, seen = len(rows(trace)), len(rows(intake))
        first.touch(exist_ok=False)
        try:
            slow = jobs.submit(read_at, clean, 0)
            wait(first.with_suffix('.entered').exists, reader)
            second.touch(exist_ok=False)
            fast = jobs.submit(read_at, guard, 0)
            wait(second.with_suffix('.entered').exists, reader)
            took = rows(trace)[mark:]
            assert len(took) == 6 and [r[2:] for r in took] == plans[0][:3] + plans[1][:3], took
            assert took[2][1] != took[5][1], took
            assert not slow.done() and not fast.done()
            if dirty is not None:
                sync = jobs.submit(os.fsync, dirty.fileno())
                wait(lambda: [r[0] for r in rows(intake)[seen:]].count('20') == 1, a.owner)
            later = jobs.submit(read_at, guard, 4096)
            wait(lambda: [r[0] for r in rows(intake)[seen:]].count('15') == 3, a.owner)
            got = [r for r in rows(intake)[seen:] if r[0] == '15']
            assert len({r[1] for r in got}) == 3 and got[0][3] != got[1][3] == got[2][3], got
            assert not later.done() and len(rows(trace)) == mark + 6
            second.with_suffix('.release').touch(exist_ok=False)
            assert fast.result(timeout=3) == a.guard[:4096]
            if case == 'retry':
                assert later.result(timeout=2) == a.guard[4096:8192]
                after = rows(trace)[mark+6:]
                assert [r[2:] for r in after] == plans[1][3:] + plans[1], after
                assert all(r[1] != took[2][1] for r in after), after
            assert read_at(peer, 0) == b.clean[:4096]
            assert [r[2:] for r in rows(trace)[-4:]] == plans[2]
            assert not slow.done()
            if case != 'retry':
                assert not later.done(), a.log.read_text()[-7000:]
                if dirty is not None:
                    assert not sync.done()
            assert [selector_images(p) for p in pools] == before
            first.with_suffix('.release').touch(exist_ok=False)
            assert slow.result(timeout=5) == a.clean[:4096]
            if dirty is not None:
                sync.result(timeout=5)
                a.start_bytes = a.edit
            assert later.result(timeout=5) == a.guard[4096:8192]
            print('READS', got, 'CONFLICT', dirty is not None, 'HELD-WORKERS', took[2][1], took[5][1], flush=True)
        finally:
            for hold in (first, second):
                hold.with_suffix('.release').touch(exist_ok=True)
    for pool in pools:
        result = json.loads(command(cli, 'pool', 'scrub', pool.name, '--json'))
        assert result['pass'] and result['blocks_clean'] > 0, result
        pool.close_mount()
        pool.start(readonly=True)
        pool.verify(pool.start_bytes)
        pool.close_mount()
    print(f'READ_DEFERRED_HEAD_EXACT cut={case} unchanged held roots, exact reopen and scrub', flush=True)


with tempfile.TemporaryDirectory(prefix='qa-mixed-', dir=scratch) as root:
    root = Path(root)
    service = root / 'service'
    service.mkdir(mode=0o700)
    pools = [Pool(root / str(i), i) for i in range(2)]
    workers = []
    try:
        for pool in pools:
            pool.create()
        for binary, socket in [('service', 'write'), ('reader', 'read')]:
            env = os.environ.copy()
            if binary == 'reader':
                env.update(LD_PRELOAD=str(base / 'hold.so'), QA_READ_TRACE=str(root / 'read-trace'),
                           QA_HELD_MEMBER=str(pools[0].member), QA_PEER_MEMBER=str(pools[1].member),
                           QA_READ_ARM=str(root / 'interrupt-hold'), QA_READ_HOLD_PAYLOAD='1',
                           QA_READ_ARM_SECOND=str(root / 'second-hold'))
            workers.append(sp.Popen([base / binary, service, '2'], env=env))
            wait((service / socket).is_socket, workers[-1])
        for pool in pools:
            pool.start(service=service)
        deferred_read(pools, workers[1], root)
    except BaseException:
        for pool in pools:
            if pool.log.exists():
                print(pool.log.read_text(), file=sys.stderr)
        raise
    finally:
        for pool in pools:
            pool.cleanup()
        for worker in workers:
            stop(worker)
