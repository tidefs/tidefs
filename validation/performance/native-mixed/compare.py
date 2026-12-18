# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Disposable Linux mixed overwrites and clean direct reads, with no delay hooks."""
from collections import Counter
import contextlib
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import statistics
import subprocess as sp
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor

base, scratch = map(Path, sys.argv[1:3])
arm, round_id, count, repeats = sys.argv[3:7]
count, repeats = int(count), int(repeats)
pair_arms = ('pair-control', 'pair', 'pair-openzfs', 'pair-route', 'sync-breakdown')
assert arm in {*pair_arms, 'stock', 'inline', 'shared', 'openzfs', 'route', 'attribute', 'ordinary', 'ordinary-route'}
assert count in (1, 2) and 1 <= repeats <= 64
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert scratch.is_mount() and base.is_dir()
cli = base / ('stock' if arm == 'stock' else 'trial')
zfs = arm in ('openzfs', 'pair-openzfs')
status_trace = os.environ.get('QA_WRITE_STATUS') in ('trace', 'suppress')
suppress_status = os.environ.get('QA_WRITE_STATUS') == 'suppress'
assert not status_trace or arm == 'sync-breakdown'
assert not suppress_status or count == 2
dirty_width = int(os.environ.get('QA_DIRTY_WIDTH', '0'))
assert dirty_width in (0, 1, 2) and (not dirty_width or arm == 'sync-breakdown')
content_pair = os.environ.get('QA_CONTENT_PAIR') == '1'
assert not content_pair or dirty_width in (1, 2)
content_pair_cut = os.environ.get('QA_CONTENT_PAIR_CUT', '')
assert content_pair_cut in ('', 'kill', 'release')
assert not content_pair_cut or (content_pair and count == dirty_width == 2)
readers_per_pool = 2 if arm in pair_arms else 1
traced_route = arm in ('route', 'ordinary-route', 'pair-route')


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


def nearest(samples):
    return [statistics.median(samples), sorted(samples)[(95 * len(samples) + 99) // 100 - 1]]


class Pool:
    def __init__(self, path, index):
        self.path = path
        self.path.mkdir()
        self.name = f'qamixed{secrets.token_hex(5)}'
        self.mountpoint = path / 'mount'
        self.mountpoint.mkdir()
        self.member = path / 'member'
        self.owner = self.loop = None
        self.active = False
        self.log = path / 'owner.log'
        self.start_bytes = payload(index, 'seed')
        self.clean = payload(index, 'clean')
        self.guard = payload(index, 'guard')
        self.edits = [payload(index, n) for n in range(repeats)]

    def create(self):
        with self.member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 512 << 20)
            os.fsync(f.fileno())
        if zfs:
            self.loop = Path(command('losetup', '--find', '--show', self.member))
            self.loop_identity = self.loop.stat().st_rdev
            command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', self.mountpoint,
                    '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off',
                    '-O', 'recordsize=128K', '-O', 'sync=standard', '-O', 'dedup=off',
                    self.name, self.loop)
            self.active = True
            props = dict(line.split('\t') for line in command('zfs', 'get', '-Hp', '-o', 'property,value',
                'atime,checksum,compression,dedup,recordsize,sync,encryption', self.name).splitlines())
            assert props == dict(atime='off', checksum='blake3', compression='off', dedup='off',
                                 recordsize='131072', sync='standard', encryption='off'), props
            assert str(self.loop) in command('zpool', 'status', '-P', self.name)
        else:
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
        if zfs:
            ro = ['-o', 'readonly=on'] if readonly else []
            command('zpool', 'import', '-d', self.loop, '-o', 'cachefile=none', *ro, self.name)
            self.active = True
        else:
            env = os.environ.copy()
            if service:
                env.update(TIDEFS_QA_NATIVE_CONTENT_FSYNC='1', TIDEFS_QA_HOST_WRITE_BATCH=str(service),
                           TIDEFS_QA_HOSTED_READ=str(service))
                if traced_route:
                    env['TIDEFS_QA_HOST_WRITE_TRACE'] = '1'
                if status_trace:
                    env['TIDEFS_QA_WRITE_STATUS'] = '1'
                if arm in ('ordinary', 'ordinary-route', 'pair-control', 'pair', 'pair-route', 'sync-breakdown'):
                    env['TIDEFS_QA_NATIVE_ORDINARY_READ'] = '1'
                if arm in ('pair', 'pair-route', 'sync-breakdown'):
                    env['TIDEFS_QA_NATIVE_ORDINARY_READ_PAIR'] = '1'
                if arm in ('attribute', 'pair-route', 'sync-breakdown'):
                    env['TIDEFS_QA_NATIVE_ATTRIBUTION'] = '1'
                if arm == 'sync-breakdown':
                    env['TIDEFS_QA_NATIVE_SYNC_BREAKDOWN'] = '1'
                    env['TIDEFS_QA_NATIVE_QUEUE_PUBLICATION'] = '1'
                    env['TIDEFS_QA_NATIVE_RAW_CALLS'] = '1'
                    if content_pair:
                        env['TIDEFS_QA_NATIVE_CONTENT_PAIR'] = '1'
            ro = ['--read-only'] if readonly else []
            with self.log.open('ab') as log:
                self.owner = sp.Popen([cli, 'pool', 'import', self.name, '--foreground', '--exit-on-unmount',
                    '--mountpoint', self.mountpoint, '--coherency', 'strict', '--options', 'noatime',
                    *ro, '--devices', self.member], env=env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
            wait(self.mountpoint.is_mount, self.owner)
        assert self.mountpoint.is_mount()

    def close_mount(self):
        if self.active:
            command('zpool', 'export', self.name)
            self.active = False
        elif self.owner is not None:
            command('umount', '--no-canonicalize', self.mountpoint)
            assert self.owner.wait(timeout=20) == 0, self.log.read_text()
            self.owner = None
        assert not self.mountpoint.is_mount()

    def verify(self, current):
        assert (self.mountpoint / 'data').read_bytes() == current
        assert (self.mountpoint / 'clean').read_bytes() == self.clean
        assert (self.mountpoint / 'guard').read_bytes() == self.guard

    def cleanup(self):
        if self.active:
            command('zpool', 'export', self.name)
        try:
            if self.mountpoint.is_mount():
                command('umount', '--lazy', '--no-canonicalize', self.mountpoint)
        finally:
            stop(self.owner)
        if self.loop:
            assert self.loop.stat().st_rdev == self.loop_identity
            assert command('losetup', '-n', '-O', 'BACK-FILE', self.loop) == str(self.member)
            command('losetup', '-d', self.loop)



def process_ticks(pid):
    fields = Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
    return int(fields[11]) + int(fields[12])


def guest_ticks():
    return list(map(int, Path('/proc/stat').read_text().splitlines()[0].split()[1:9]))


def selector_images(pool):
    with pool.member.open('rb', buffering=0) as member:
        return tuple(os.pread(member.fileno(), 216, off) for off in (282624, 286720, 290816))


def require_status_trace(pools, worker_log, expected_loss):
    worker = {}
    accepted = {}
    spans = {}
    for line in worker_log.read_text().splitlines():
        if line.startswith('qa-write-worker '):
            _, accept, tag, event, value = line.split()
            if event == 'accept-pid':
                assert accept not in accepted
                accepted[accept] = int(value)
            if tag != '-':
                spans.setdefault(accept, (tag, {}))[1][event] = int(value)
    for accept, (tag, events) in spans.items():
        assert tag not in worker and accept in accepted, (accept, tag, events)
        worker[tag] = events
    assert worker
    seen = set()
    loss = []
    for p in pools:
        owner = {}
        for line in p.log.read_text().splitlines():
            if line.startswith('qa-write-owner '):
                _, tag, event, value = line.split()
                events = owner.setdefault(tag, {})
                assert event not in events, (tag, events, line)
                events[event] = int(value)
        assert owner, p.log
        for tag, events in owner.items():
            obs = worker[tag]
            assert tag not in seen and events['submit'] == 20 and obs['frame'] == 0 and obs['transfer'] == 0, (tag, events, obs)
            seen.add(tag)
            if 'suppressed' in obs:
                assert events == {'submit': 20, 'length': 0} and 'send' not in obs, (tag, events, obs)
                loss.append((p.path.name, tag))
            else:
                assert events == {'submit': 20, 'status': 0} and obs['send'] == 4, (tag, events, obs)
    assert seen == worker.keys() and len(loss) == expected_loss, (seen ^ worker.keys(), loss)
    print('WRITE_STATUS', json.dumps(dict(jobs=len(seen), accepted=len(accepted), loss=loss)), flush=True)


def require_eio(op):
    try:
        op()
    except OSError as error:
        assert error.errno == errno.EIO, error
    else:
        raise AssertionError('expected EIO')


def background_status_cut(pools, workers, worker_log, token):
    a, b = pools
    last = None
    failed = False
    fd = os.open(a.mountpoint / 'data', os.O_WRONLY)
    try:
        for i, body in enumerate(a.edits):
            assert os.pwrite(fd, body, 0) == len(body)
            os.fsync(fd)
            last = body
            # No pending file edit and no FUSE request until the scheduler
            # consumes the arm in a member append or this bounded gap ends.
            if i < 1:
                continue
            before = selector_images(a)
            token.touch(exist_ok=False)
            limit = time.monotonic() + 0.60
            while token.exists() and time.monotonic() < limit:
                time.sleep(.015)
            if token.exists():
                try:
                    token.unlink()
                except FileNotFoundError:
                    pass
                else:
                    continue
            wait(lambda: 'background-reclaim: mounted reclaim requires reopen:' in a.log.read_text(), a.owner)
            assert workers[0].poll() is None
            after = selector_images(a)
            assert before[:2] == after[:2], (i, before[:2], after[:2])
            print('RECLAIM_CUT', json.dumps(dict(overwrites=i+1, normals_unchanged=True,
                                                witness_unchanged=before[2] == after[2])), flush=True)
            require_eio(lambda: os.pwrite(fd, a.start_bytes, 0))
            assert selector_images(a) == after
            failed = True
            break
    finally:
        if failed:
            try:
                os.close(fd)
            except OSError as error:
                assert error.errno == errno.EIO, error
        else:
            os.close(fd)
    assert failed, 'no background reclaim batch was suppressed'
    with (b.mountpoint / 'data').open('r+b', buffering=0) as out:
        assert out.write(b.edits[-1]) == len(b.edits[-1])
        os.fsync(out.fileno())
    b.verify(b.edits[-1])
    b.close_mount()
    command('umount', '--lazy', '--no-canonicalize', a.mountpoint)
    stop(a.owner)
    a.owner = None
    require_status_trace(pools, worker_log, 1)
    for pool, expected in ((a, last), (b, b.edits[-1])):
        pool.start(readonly=True)
        pool.verify(expected)
        pool.close_mount()
    print('WRITE_COLD_EXACT 2', flush=True)


def native_pair_cut(pools, workers, root):
    a, b = pools
    fence = root / 'pair-hold'
    before = selector_images(a)
    files = [os.open(a.mountpoint / name, os.O_WRONLY) for name in ('data', 'guard')]
    peer_edit = b.edits[0]
    new_a = a.edits[0]
    new_guard = payload(0, 'paired-cut')
    try:
        for fd, value in zip(files, (new_a, new_guard)):
            assert os.pwrite(fd, value, 0) == len(value)
        fence.touch(exist_ok=False)
        with ThreadPoolExecutor(max_workers=2) as jobs:
            head, tail = (jobs.submit(os.fsync, fd) for fd in files)
            wait(lambda: (root / 'pair-hold.entered').exists(), workers[0])
            assert a.log.read_text().splitlines().count('qa-native-content-pair') == 1
            assert not head.done() and not tail.done()
            assert selector_images(a) == before
            with (b.mountpoint / 'data').open('r+b', buffering=0) as writer:
                assert writer.write(peer_edit) == len(peer_edit)
                os.fsync(writer.fileno())
            assert not head.done() and not tail.done() and selector_images(a) == before
            if content_pair_cut == 'kill':
                workers[0].kill()
                workers[0].wait(timeout=10)
                for task in (head, tail):
                    require_eio(lambda: task.result(timeout=10))
                require_eio(lambda: os.pwrite(files[1], a.guard, 0))
                assert selector_images(a) == before
            else:
                (root / 'pair-hold.release').touch(exist_ok=False)
                for task in (head, tail):
                    task.result(timeout=10)
                assert selector_images(a) != before
    finally:
        for fd in files:
            try:
                os.close(fd)
            except OSError as error:
                if content_pair_cut != 'kill' or error.errno != errno.EIO:
                    raise
    if content_pair_cut == 'kill':
        # Provider failure is host-wide. Cold-import both acknowledged
        # frontiers without requiring a new write from peer shutdown.
        for pool in (a, b):
            command('umount', '--lazy', '--no-canonicalize', pool.mountpoint)
            stop(pool.owner)
            pool.owner = None
    else:
        b.verify(peer_edit)
        b.close_mount()
        a.guard = new_guard
        a.verify(new_a)
        result = json.loads(command(cli, 'pool', 'scrub', a.name, '--json'))
        assert result['pass'] and result['blocks_clean'] > 0, result
        a.close_mount()
    for pool, expected in ((a, a.start_bytes if content_pair_cut == 'kill' else new_a), (b, peer_edit)):
        pool.start(readonly=True)
        pool.verify(expected)
        pool.close_mount()
    print('PAIR_CUT_EXACT', content_pair_cut, 'peer-progress', flush=True)


def native_dirty_baseline(pools):
    with ThreadPoolExecutor(max_workers=2 * len(pools)) as jobs:
        for epoch in range(repeats):
            plans = []
            with contextlib.ExitStack() as stack:
                for pool in pools:
                    pairs = []
                    for i, name in enumerate(('data', 'guard')[:dirty_width]):
                        fd = os.open(pool.mountpoint / name, os.O_WRONLY)
                        stack.callback(os.close, fd)
                        body = pool.edits[epoch] if i == 0 else payload(pool.path.name, f'guard-{epoch}')
                        pairs.append((fd, body))
                    plans.append((pool, pairs, pool.log.stat().st_size))
                for _, pairs, _ in plans:
                    for fd, body in pairs:
                        assert os.pwrite(fd, body, 0) == len(body)
                # Both buffers have been admitted. Issue real full fsyncs over
                # distinct handles; neither thread can wait for an older reply.
                go = threading.Barrier(dirty_width * len(pools) + 1)

                def sync(fd):
                    go.wait(timeout=10)
                    os.fsync(fd)

                replies = [jobs.submit(sync, fd) for _, pairs, _ in plans for fd, _ in pairs]
                go.wait(timeout=10)
                for reply in replies:
                    reply.result(timeout=15)
                for pool, pairs, start in plans:
                    with pool.log.open('r') as log:
                        log.seek(start)
                        rows = log.read().splitlines()
                    parts = Counter(line for line in rows if line.startswith('qa-native-member-sync '))
                    select = sum(line.startswith('qa-native-raw-calls prepared-select ') for line in rows)
                    prepare = sum(line.startswith('qa-native-raw-calls prepare ') for line in rows)
                    clean = sum(line.startswith('qa-native-inode-sync-clean ') for line in rows)
                    pair = rows.count('qa-native-content-pair')
                    assert pair == int(content_pair and dirty_width == 2), (pair, rows)
                    assert select == prepare == 1 and clean == dirty_width - 1, (parts, prepare, select, clean, rows)
                    print('DIRTY_SAMPLE', json.dumps(dict(width=dirty_width, pools=len(pools), epoch=epoch,
                          pool=pool.path.name, member=dict(parts), prepare=prepare, select=select, clean=clean, pair=pair, enabled=content_pair)), flush=True)
                    if dirty_width == 2:
                        pool.guard = pairs[1][1]
        for pool in pools:
            pool.verify(pool.edits[-1])
            pool.close_mount()
            pool.start(readonly=True)
            pool.verify(pool.edits[-1])
            pool.close_mount()
    print('DIRTY_COLD_EXACT', len(pools), flush=True)


with tempfile.TemporaryDirectory(prefix='qa-mixed-', dir=scratch) as root:
    root = Path(root)
    service = root / 'service' if arm in ('shared', 'route', 'attribute', 'ordinary', 'ordinary-route', 'pair', 'pair-control', 'pair-route', 'sync-breakdown') else None
    if service:
        service.mkdir(mode=0o700)
    pools = [Pool(root / str(i), i) for i in range(count)]
    workers = []
    worker_log = root / 'write-status.log'
    token = root / 'suppress-next-status'
    try:
        for pool in pools:
            pool.create()
        if service:
            for binary, socket in [('service', 'write'), ('reader', 'read')]:
                env = os.environ.copy()
                if traced_route and binary == 'reader':
                    env.update(LD_PRELOAD=str(base / 'hold.so'), QA_READ_TRACE=str(root / 'read-trace'),
                               QA_HELD_MEMBER=str(pools[0].member))
                    if count == 2:
                        env['QA_PEER_MEMBER'] = str(pools[1].member)
                if content_pair_cut and binary == 'service':
                    env.update(LD_PRELOAD=str(base / 'hold.so'), QA_HELD_MEMBER=str(pools[0].member),
                               QA_ARM=str(root / 'pair-hold'), QA_PROVIDER_TRACE=str(root / 'pair-worker'))
                if status_trace and binary == 'service':
                    env['TIDEFS_QA_WRITE_STATUS'] = '1'
                    if suppress_status:
                        env.update(TIDEFS_QA_WRITE_STATUS_MEMBER=str(pools[0].member),
                                   TIDEFS_QA_WRITE_STATUS_ARM=str(token))
                    with worker_log.open('wb') as log:
                        workers.append(sp.Popen([base / binary, service, '2'], env=env, stderr=log))
                else:
                    workers.append(sp.Popen([base / binary, service, '2'], env=env))
                wait((service / socket).is_socket, workers[-1])
        for pool in pools:
            pool.start(service=service)
        if content_pair_cut:
            native_pair_cut(pools, workers, root)
            sys.exit(0)
        if dirty_width:
            native_dirty_baseline(pools)
            sys.exit(0)
        if suppress_status:
            background_status_cut(pools, workers, worker_log, token)
            sys.exit(0)
        participants = (1 + readers_per_pool) * count
        barrier = threading.Barrier(participants)

        def writer(pool, fd):
            result = []
            for body in pool.edits:
                barrier.wait(timeout=15)
                start = time.perf_counter_ns()
                assert os.pwrite(fd, body, 0) == len(body)
                os.fsync(fd)
                result.append(time.perf_counter_ns() - start)
            return result

        def reader(fd, expected):
            result = []
            with mmap.mmap(-1, 65536) as buffer:
                for _ in range(repeats):
                    barrier.wait(timeout=15)
                    for i in range(8):
                        offset = 4096 * i
                        start = time.perf_counter_ns()
                        n = os.preadv(fd, [buffer], offset)
                        result.append(time.perf_counter_ns() - start)
                        assert n == len(buffer) and buffer[:] == expected[offset:offset + n]
            return result

        def sample():
            pids = {'client': [os.getpid()], 'owner': [p.owner.pid for p in pools if p.owner],
                    'worker': [p.pid for p in workers]}
            return {k: sum(process_ticks(pid) for pid in v) for k, v in pids.items()}

        with contextlib.ExitStack() as stack, ThreadPoolExecutor(max_workers=participants) as jobs:
            fds = []
            for pool in pools:
                write_fd = os.open(pool.mountpoint / 'data', os.O_RDWR)
                stack.callback(os.close, write_fd)
                read_fds = []
                for name in ('clean', 'guard')[:readers_per_pool]:
                    read_fd = os.open(pool.mountpoint / name, os.O_RDONLY | os.O_DIRECT)
                    stack.callback(os.close, read_fd)
                    read_fds.append((read_fd, getattr(pool, name)))
                fds.append((write_fd, read_fds))
            cpu_start, system_start = sample(), guest_ticks()
            start = time.perf_counter_ns()
            writers = [jobs.submit(writer, pool, pair[0]) for pool, pair in zip(pools, fds)]
            readers = [jobs.submit(reader, fd, expected) for _, files in fds for fd, expected in files]
            write_time = [x for job in writers for x in job.result()]
            read_time = [x for job in readers for x in job.result()]
            elapsed = time.perf_counter_ns() - start
            cpu_end, system_end = sample(), guest_ticks()
        if traced_route:
            for pool in pools:
                text = pool.log.read_text()
                print('ROUTE', pool.name, 'parked content turns:', text.count('qa-ordinary-dependencies-posted '), flush=True)
            trace = root / 'read-trace'
            physical = trace.read_text().splitlines() if trace.exists() else []
            print('ROUTE worker member preads:', len(physical), flush=True)
        for pool in pools:
            pool.close_mount()
            if arm in ('attribute', 'pair-route', 'sync-breakdown'):
                rows = pool.log.read_text().splitlines()
                intake, = [tuple(map(int, row.split()[1:])) for row in rows if row.startswith('qa-native-read-intake ')
                           and row != 'qa-native-read-intake 0 0 0']
                decisions = Counter(row.split()[1] for row in rows if row.startswith('qa-native-read-decision '))
                phases = [tuple(map(int, row.split()[1:])) for row in rows if row.startswith('qa-native-write-phase ')]
                detail = Counter(row.split(maxsplit=1)[1] for row in rows
                                 if row.startswith(('qa-native-read-view ', 'qa-native-read-engine ',
                                                    'qa-native-read-transport ')))
                assert sum(intake) == readers_per_pool * 8 * repeats and sum(decisions.values()) == intake[1], (intake, decisions)
                assert len(phases) == repeats and all(len(row) == 6 for row in phases), phases
                if arm == 'sync-breakdown':
                    sync_phases = [tuple(map(int, row.split()[1:])) for row in rows if row.startswith('qa-native-sync-ns ')]
                    assert len(sync_phases) == repeats and all(len(row) == 8 and row[3] > 0 for row in sync_phases)
                    assert all(sum(split) <= older[4] * 1000 + 999
                               for older, split in zip(phases, sync_phases)), (phases, sync_phases)
                    checkpoints = [row.split()[1:] for row in rows if row.startswith('qa-native-checkpoint-ns ')]
                    if checkpoints:
                        checkpoint_phases = [(r[0], list(map(int, r[1:]))) for r in checkpoints]
                        assert len(checkpoint_phases) == repeats
                        assert all(len(times) == 5 and times[4] > 0 and sum(times) <= envelope[3]
                                   for (_, times), envelope in zip(checkpoint_phases, sync_phases))
                        print('CHECKPOINT', json.dumps(dict(pool=pool.path.name, pools=count, round=round_id,
                            samples=checkpoint_phases)), flush=True)
                    granular = [row for row in rows if row.startswith('qa-native-checkpoint-choice ')]
                    if granular:
                        observation = []
                        current = {}
                        for line in rows:
                            tag, _, payload = line.partition(' ')
                            if tag == 'qa-native-reclaim-ns':
                                current = {'reclaim': list(map(int, payload.split()))}
                            elif tag == 'qa-native-raw-calls':
                                role, *fields = payload.split()
                                if role == 'other-select':
                                    continue  # non-witness selection outside the measured path
                                assert current and role not in current, (line, current)
                                current[role] = list(map(int, fields))
                            elif tag == 'qa-native-raw-final':
                                assert current and tag not in current, (line, current)
                                current[tag] = payload.split()
                            elif tag in ('qa-native-shared-ns', 'qa-native-shared-seal-ns', 'qa-native-pool-ns', 'qa-native-checkpoint-choice'):
                                assert current and tag not in current, (line, current)
                                current[tag] = payload.split()
                            elif tag == 'qa-native-checkpoint-ns':
                                observation.append(current)
                                current = {}
                        assert len(observation) == repeats
                        for r, (_, outer) in zip(observation, checkpoint_phases):
                            assert sum(r['reclaim'][:3]) <= outer[3] and r['qa-native-checkpoint-choice'] == ['combined'], r
                            route, *pool_phase = r['qa-native-pool-ns']
                            pool_phase = list(map(int, pool_phase))
                            assert sum(pool_phase) <= outer[4], r
                            if route == 'shared':
                                stages = list(map(int, r['qa-native-shared-ns']))
                                seal = list(map(int, r['qa-native-shared-seal-ns']))
                                assert sum(stages) <= pool_phase[1] and sum(seal[1:]) <= stages[2], r
                                prepare, select = (r[phase] for phase in ('prepare', 'prepared-select'))
                                assert len(prepare) == len(select) == 11 and prepare[2] == select[2] == 1, r
                                assert sum(prepare[3:6]) <= sum(prepare[6:]) <= seal[2], r
                                assert sum(select[3:6]) <= sum(select[6:]) <= stages[4], r
                                final, final_ns = r['qa-native-raw-final']
                                assert final in ('full', 'covered') and int(final_ns) <= stages[4], r
                            else:
                                assert route == 'protected', r
                        print('DETAIL', json.dumps(dict(pool=pool.path.name, pools=count, round=round_id,
                            samples=observation)), flush=True)
                    print('SYNC', json.dumps(dict(pool=pool.path.name, pools=count, round=round_id,
                        phases_ns=sync_phases)), flush=True)
                print('ATTR', json.dumps(dict(pool=pool.path.name, pools=count, round=round_id,
                    outside=intake[0], considered=intake[1], behind=intake[2], decisions=decisions,
                    detail=detail, write_phases_us=phases)), flush=True)
            pool.start(readonly=True)
            pool.verify(pool.edits[-1])
            pool.close_mount()
        if status_trace:
            require_status_trace(pools, worker_log, 0)
        print(json.dumps(dict(arm=arm, round=round_id, pools=count, writes=len(write_time), reads=len(read_time),
              elapsed_ms=elapsed / 1e6, write_median_p95_us=[n / 1e3 for n in nearest(write_time)],
              read_median_p95_us=[n / 1e3 for n in nearest(read_time)], exact=True,
              cpu_ticks={k: cpu_end[k] - cpu_start[k] for k in cpu_start},
              guest_ticks=[b - a for a, b in zip(system_start, system_end)])), flush=True)
    except SystemExit:
        raise
    except BaseException:
        if worker_log.exists():
            print(worker_log.read_text(), file=sys.stderr)
        for pool in pools:
            if pool.log.exists():
                print(pool.log.read_text(), file=sys.stderr)
        raise
    finally:
        for pool in pools:
            pool.cleanup()
        for worker in workers:
            stop(worker)
