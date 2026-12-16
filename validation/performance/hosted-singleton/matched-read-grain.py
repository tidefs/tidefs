# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Price verified small reads and durable replacement writes on disposable members."""
import contextlib
import hashlib
import json
import mmap
import os
import random
import statistics
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

bins, scratch = map(Path, sys.argv[1:3])
arm, round_id, count = sys.argv[3], *map(int, sys.argv[4:6])
assert arm in ('t128', 't16', 't4', 'z128', 'manifest', 'pages', 'reuse', 'zlocal', 'buffered-control', 'buffered-pages', 'zbuffered') and 1 <= count <= 16
locality = arm in ('manifest', 'pages', 'reuse', 'zlocal', 'buffered-control', 'buffered-pages', 'zbuffered')
assert not locality or count >= 2
assert os.geteuid() == 0 and scratch.is_mount()
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert not any(k.startswith(('TIDEFS_TEST_', 'TIDEFS_QA_', 'TIDEFS_EXPERIMENT_')) for k in os.environ)
cli = bins / 'tidefsctl'
zfs = arm in ('z128', 'zlocal', 'zbuffered')
buffered = arm in ('buffered-control', 'buffered-pages', 'zbuffered')
page_size = 4096
size = 256 << 10
chunk_size = size // 2


def command(*args):
    return sp.check_output(args, text=True, timeout=30).strip()


def sync_directory(path):
    fd = os.open(path, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_file(path, payload):
    with path.open('wb', buffering=0) as writer:
        assert writer.write(payload) == len(payload)
        os.fsync(writer.fileno())


def stop(process):
    if process is not None and process.poll() is None:
        process.kill()
        process.wait(timeout=10)


def process_cpu(pid):
    fields = Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf('SC_CLK_TCK')


def guest_steal_ticks():
    return int(Path('/proc/stat').read_text().splitlines()[0].split()[8])


def median_p95(samples):
    return [statistics.median(samples), sorted(samples)[(95 * len(samples) + 99) // 100 - 1]]


with tempfile.TemporaryDirectory(prefix='qag', dir=scratch) as area:
    root = Path(area)
    name = root.name
    member = root / 'member'
    with member.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 512 << 20)
        os.fsync(f.fileno())
    disk = Path(command('losetup', '--find', '--show', member))
    disk_id = disk.stat().st_rdev
    stat = Path('/sys/class/block') / disk.name / 'stat'
    mountpoint = root / 'mnt'
    mountpoint.mkdir()
    endpoint = root / 'service'
    endpoint.mkdir(mode=0o700)
    owner = worker = None
    imported = False
    env = os.environ.copy()
    if not zfs and not locality:
        env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(int(arm[1:]) << 10)
    log = root / 'owner.log'

    def start_worker():
        child = sp.Popen([bins / 'tidefs-host-selector', '--read', endpoint, '1'], env=env)
        try:
            deadline = time.monotonic() + 6
            while not (endpoint / 'read').is_socket():
                assert time.monotonic() < deadline and child.poll() is None
                time.sleep(.01)
            return child
        except BaseException:
            stop(child)
            raise

    def user_cpu():
        phases = {'client': process_cpu(os.getpid())}
        if not zfs:
            phases.update(owner=process_cpu(owner.pid), worker=process_cpu(worker.pid))
        return phases

    def member_stats():
        fields = list(map(int, stat.read_text().split()))
        return {'read_bytes': 512 * fields[2], 'written_bytes': 512 * fields[6], 'flushes': fields[15]}

    def phase(before):
        start, counters = before
        seconds = time.monotonic() - start
        return dict(seconds=seconds, **{k: v - counters[k] for k, v in member_stats().items()})

    def start_phase():
        return time.monotonic(), member_stats()

    def mount_tide(read_only=False, hosted=False):
        child_env = env.copy()
        argv = [cli, 'pool', 'import', name, '--foreground', '--devices', disk,
                '--mountpoint', mountpoint, '-o', 'noatime']
        if read_only:
            argv += ['--read-only']
        if hosted:
            child_env.update(TIDEFS_EXPERIMENT_HOST_READ=str(endpoint), TIDEFS_EXPERIMENT_HOST_READ_MANIFEST='1')
            if arm in ('pages', 'buffered-pages'):
                child_env['TIDEFS_EXPERIMENT_HOST_READ_PAGES'] = '1'
            if arm == 'buffered-pages':
                child_env['TIDEFS_EXPERIMENT_HOST_BUFFERED_READ'] = '1'
            elif arm == 'reuse':
                child_env['TIDEFS_EXPERIMENT_HOST_READ_PAGE_REUSE'] = '1'
        with log.open('ab') as out:
            child = sp.Popen(argv, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=child_env)
        try:
            deadline = time.monotonic() + 16
            while time.monotonic() < deadline:
                assert child.poll() is None, log.read_text()
                if mountpoint.is_mount():
                    status = sp.run([cli, 'pool', 'status', name], capture_output=True, timeout=5)
                    if status.returncode == 0:
                        return child
                time.sleep(.025)
            raise AssertionError('TideFS import did not serve its mounted owner')
        except BaseException:
            stop(child)
            raise

    def export():
        global imported
        if zfs:
            command('zpool', 'export', name)
            imported = False
        else:
            command(cli, 'pool', 'export', name)
            assert owner.wait(timeout=18) == 0, log.read_text()
        assert not mountpoint.is_mount()

    def remount(read_only=False, hosted=False):
        global owner, imported
        if zfs:
            args = ['-o', 'readonly=on'] if read_only else []
            command('zpool', 'import', '-d', disk, '-o', 'cachefile=none', *args, name)
            imported = True
            assert command('zpool', 'get', '-H', '-o', 'value', 'readonly', name) == ('on' if read_only else 'off')
        else:
            owner = mount_tide(read_only, hosted)
        assert mountpoint.is_mount()

    def payload(index, version):
        return hashlib.shake_256(f'grain:{index}:{version}'.encode()).digest(size)

    def assert_exact(expected):
        assert sorted(p.name for p in mountpoint.iterdir()) == sorted(expected)
        for path, want in expected.items():
            assert (mountpoint / path).read_bytes() == want, path

    try:
        if zfs:
            assert not command('zpool', 'list', '-Ho', 'name')
            assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
            command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', mountpoint,
                    '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off',
                    '-O', 'dedup=off', '-O', 'recordsize=128K', '-O', 'sync=standard', name, disk)
            imported = True
            props = dict(line.split('\t') for line in command('zfs', 'get', '-Hp', '-o', 'property,value',
                'atime,checksum,compression,dedup,recordsize,sync,encryption', name).splitlines())
            assert props == dict(atime='off', checksum='blake3', compression='off', dedup='off',
                                 recordsize='131072', sync='standard', encryption='off'), props
            assert disk.name in command('zpool', 'status', '-P', name)
        else:
            for attempt in range(10):
                create = sp.run([cli, 'pool', 'create', '--no-mount', name, '--devices', disk], env=env,
                                capture_output=True, text=True, timeout=25)
                if create.returncode == 0:
                    break
                assert attempt < 9 and 'is locked by another holder' in create.stderr, create.stderr
                time.sleep(.15)
            if locality:
                worker = start_worker()
            owner = mount_tide(hosted=locality)
        assert command('findmnt', '-nr', '-M', mountpoint, '-o', 'FSTYPE') == ('zfs' if zfs else 'fuse')
        initial = {f'f{i:03}': payload(i, 0) for i in range(count)}
        second = {f'f{i:03}': payload(i, 1) for i in range(count)}
        for path in initial:
            (mountpoint / path).touch(exist_ok=False)
        sync_directory(mountpoint)

        def write_and_export(expected):
            work = start_phase()
            for name_, data in expected.items():
                write_file(mountpoint / name_, data)
            sync_directory(mountpoint)
            active = phase(work)
            drain = start_phase()
            export()
            return dict(active=active, export=phase(drain), total=phase(work))

        first_write = write_and_export(initial)
        remount(hosted=locality)
        assert_exact(initial)
        overwrite = write_and_export(second)
        remount(read_only=True)
        assert_exact(second)
        export()

        # A fresh writable import starts without owner-local learned state.
        if not zfs and worker is None:
            worker = start_worker()
        remount(hosted=True)

        def read_pages(fd, page, order, expected):
            timing = []
            steal = guest_steal_ticks()
            cpu = user_cpu()
            begin = start_phase()
            discards = []
            for offset in order:
                if buffered:
                    start = time.monotonic_ns()
                    os.posix_fadvise(fd, offset, page_size, os.POSIX_FADV_DONTNEED)
                    discards.append(time.monotonic_ns() - start)
                start = time.monotonic_ns()
                n = os.preadv(fd, (page,), offset)
                timing.append(time.monotonic_ns() - start)
                assert n == page_size and page[:] == expected[offset:offset+page_size], offset
            measured = phase(begin)
            return dict(**measured, samples=len(timing), median_p95_ns=median_p95(timing),
                        discard_median_p95_ns=median_p95(discards) if discards else None,
                        process_cpu_s={key: t - cpu[key] for key, t in user_cpu().items()},
                        guest_steal_ticks=guest_steal_ticks() - steal)

        reads = {}
        if locality:
            # Both streams read every page equally. Give each a distinct open
            # file and a one-page prime, then switch the profile order by round.
            a = list(range(0, chunk_size, page_size))
            b = list(range(chunk_size, size, page_size))
            rng = random.Random(37)
            rng.shuffle(a)
            rng.shuffle(b)
            burst = a + b
            alternating = [offset for pair in zip(a, b) for offset in pair]
            profiles = [('bursts', burst), ('alternating', alternating)]
            if round_id % 2 == 0:
                profiles.reverse()
            for i, (label, order) in enumerate(profiles):
                path = f'f{i:03}'
                start = time.monotonic_ns()
                fd = os.open(mountpoint / path, os.O_RDONLY | (0 if buffered else os.O_DIRECT))
                reads[label + '_open_ns'] = time.monotonic_ns() - start
                try:
                    if buffered:
                        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                    with mmap.mmap(-1, page_size) as page:
                        # Isolate mount/manifest setup from the repeated stream.
                        reads[label + '_first'] = read_pages(fd, page, order[:1], second[path])
                        reads[label] = read_pages(fd, page, order * 8, second[path])
                finally:
                    os.close(fd)
        else:
            offsets = list(range(0, size, page_size))
            random.Random(37).shuffle(offsets)
            fd = os.open(mountpoint / 'f000', os.O_RDONLY | os.O_DIRECT)
            try:
                with mmap.mmap(-1, page_size) as page:
                    reads['first_read'] = read_pages(fd, page, offsets, second['f000'])
                    reads['repeat_read'] = read_pages(fd, page, offsets * 4, second['f000'])
            finally:
                os.close(fd)
        export()
        print(json.dumps(dict(arm=arm, round=round_id, files=count, file_bytes=size, exact=True,
                              first_write=first_write, overwrite=overwrite, **reads)), flush=True)
    except BaseException:
        if log.exists():
            print(log.read_text(), file=sys.stderr)
        raise
    finally:
        stop(worker)
        if imported:
            command('zpool', 'export', name)
        stop(owner)
        if mountpoint.is_mount():
            command('umount', '--lazy', '--no-canonicalize', mountpoint)
        assert disk.stat().st_rdev == disk_id
        assert command('losetup', '-n', '-O', 'BACK-FILE', disk) == str(member)
        command('losetup', '-d', disk)
