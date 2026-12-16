# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare durable mounted 4 KiB overwrites with an original snapshot."""
import contextlib
import errno
import hashlib
import json
import os
import statistics
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

bins, scratch = map(Path, sys.argv[1:3])
arm, round_id, count = sys.argv[3], *map(int, sys.argv[4:6])
packed = arm == 'pair-packed'
if packed:
    arm = 'pair'
damage = sys.argv[6:] == ['packed-page-damage']
assert sys.argv[6:] in ([], ['no-phases'], ['two-ready'], ['two-ready-phases'], ['packed-page-damage'])
assert not damage or (packed and count == 2)
two_ready = damage or sys.argv[6:] in (['two-ready'], ['two-ready-phases'])
trace_pair = sys.argv[6:] == ['two-ready-phases']
assert arm != 'pair' or (two_ready and count % 2 == 0)
assert not two_ready or (arm in ('posted', 'pair', 'zfs') and count % 2 == 0)
record_phases = (len(sys.argv) == 6 and arm != 'posted') or (trace_pair and arm != 'zfs')
assert arm in ('inline', 'shared', 'stable', 'window', 'fused', 'one-read', 'posted', 'pair', 'zfs') and 1 <= count <= 16
assert os.geteuid() == 0 and scratch.is_mount()
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert not any(k.startswith(('TIDEFS_TEST_', 'TIDEFS_QA_', 'TIDEFS_EXPERIMENT_')) for k in os.environ)
cli = bins / 'tidefsctl'
zfs = arm == 'zfs'
page_size = 4096
size = 256 << 10
edit_at = (128 << 10) + page_size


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
    def mounted():
        return any(row.split()[4] == str(mountpoint) for row in Path('/proc/self/mountinfo').read_text().splitlines())

    endpoint = root / 'service'
    endpoint.mkdir(mode=0o700)
    owner = worker = None
    imported = False
    env = os.environ.copy()
    log = root / 'owner.log'
    worker_log = root / 'worker.log'

    def start_worker():
        worker_env = dict(env, TIDEFS_EXPERIMENT_MAPPING_PHASES='1') if trace_pair else env
        with worker_log.open('xb') as out:
            child = sp.Popen([bins / 'tidefs-host-selector', endpoint, '1'], env=worker_env, stdout=out, stderr=sp.STDOUT)
        try:
            deadline = time.monotonic() + 6
            while not (endpoint / 'write').is_socket():
                assert time.monotonic() < deadline and child.poll() is None
                time.sleep(.01)
            return child
        except BaseException:
            stop(child)
            raise

    def user_cpu():
        phases = {'client': process_cpu(os.getpid())}
        if not zfs:
            phases['owner'] = process_cpu(owner.pid)
        if worker is not None:
            phases['worker'] = process_cpu(worker.pid)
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
            child_env['TIDEFS_EXPERIMENT_TRACE_MAPPING_RENEWAL'] = '1'
        if hosted and arm in ('shared', 'stable', 'window', 'fused', 'one-read', 'posted', 'pair'):
            child_env.update(TIDEFS_EXPERIMENT_HOST_SELECTOR=str(endpoint), TIDEFS_EXPERIMENT_PARK_SELECTOR='1')
            if arm in ('stable', 'window', 'fused', 'one-read', 'posted', 'pair'):
                child_env['TIDEFS_EXPERIMENT_SMALL_MAP'] = '1'
                if arm in ('window', 'fused', 'one-read', 'posted', 'pair'):
                    child_env['TIDEFS_EXPERIMENT_MAPPING_RECEIPT_WINDOW'] = '1'
                if arm in ('fused', 'one-read', 'posted', 'pair'):
                    child_env['TIDEFS_EXPERIMENT_MAPPING_FUSED'] = '1'
                    if record_phases:
                        child_env['TIDEFS_EXPERIMENT_MAPPING_PHASES'] = '1'
                if arm in ('one-read', 'posted', 'pair'):
                    child_env['TIDEFS_EXPERIMENT_MAPPING_ONE_READ'] = '1'
                if arm in ('posted', 'pair'):
                    child_env['TIDEFS_EXPERIMENT_HOST_MAPPING_PREPARE'] = '1'
                if arm == 'pair':
                    child_env['TIDEFS_EXPERIMENT_HOST_MAPPING_PAIR'] = '1'
        if packed and not read_only:
            child_env['TIDEFS_EXPERIMENT_RECLAIM_PACK_32'] = '1'
        if trace_pair and hosted and arm == 'pair':
            child_env['TIDEFS_EXPERIMENT_RECLAIM_PACK_STATS'] = '1'
        with log.open('ab') as out:
            child = sp.Popen(argv, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=child_env)
        try:
            deadline = time.monotonic() + 16
            while time.monotonic() < deadline:
                assert child.poll() is None, log.read_text()
                if mounted():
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
        assert not mounted()

    def remount(read_only=False, hosted=False):
        global owner, imported
        if zfs:
            args = ['-o', 'readonly=on'] if read_only else []
            command('zpool', 'import', '-d', disk, '-o', 'cachefile=none', *args, name)
            imported = True
            assert command('zpool', 'get', '-H', '-o', 'value', 'readonly', name) == ('on' if read_only else 'off')
        else:
            owner = mount_tide(read_only, hosted)
        assert mounted()

    def payload(index, version):
        return hashlib.shake_256(f'grain:{index}:{version}'.encode()).digest(size)

    def assert_exact(expected):
        assert sorted(p.name for p in mountpoint.iterdir()) == sorted(expected)
        for path, want in expected.items():
            assert (mountpoint / path).read_bytes() == want, path

    def inspect_queue():
        result = sp.run(
            [bins / 'inspector', '--ignored', '--exact', 'reclaim_persistence::tests::inspect_packed_reclaim_member', '--nocapture'],
            env=dict(env, TIDEFS_QA_PACKED_MEMBER=str(member), TIDEFS_QA_PACKED_POOL=name),
            stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=30,
        )
        assert result.returncode == 0, result.stdout
        row, = (line.split(' ', 1)[1] for line in result.stdout.splitlines() if line.startswith('QA_PACKED_STATE '))
        return json.loads(row)

    def selectors():
        # Raw receipt selector copies follow the two 4 KiB span selectors.
        span = ((270336 + 80 + 4095) // 4096) * 4096
        with disk.open('rb', buffering=0) as f:
            copies = [os.pread(f.fileno(), 216, span + slot * 4096) for slot in (2, 3, 4)]
        assert all(len(copy) == 216 and copy != bytes(216) for copy in copies)
        return copies

    def refuse_bad_page(before):
        prior = selectors()
        page = before['pages'][-1]
        offset = page['offset']
        writers = []
        try:
            for path in initial:
                writers.append(os.open(mountpoint / path, os.O_RDWR))
            for i, writer in enumerate(writers):
                assert os.pwrite(writer, payload(i, 1)[:page_size], edit_at) == page_size
            with disk.open('r+b', buffering=0) as f:
                byte = os.pread(f.fileno(), 1, offset)
                assert len(byte) == 1
                assert os.pwrite(f.fileno(), bytes([byte[0] ^ 1]), offset) == 1
                os.fsync(f.fileno())
                try:
                    try:
                        os.fsync(writers[0])
                    except OSError as error:
                        assert error.errno == errno.EIO, error
                    else:
                        raise AssertionError('paired sync accepted damage to a selected reclaim page')
                    assert selectors() == prior
                finally:
                    stop(owner)
                    assert os.pwrite(f.fileno(), byte, offset) == 1
                    os.fsync(f.fileno())
        finally:
            for writer in writers:
                try:
                    os.close(writer)
                except OSError as error:
                    assert owner.poll() is not None and error.errno in (errno.ENOTCONN, errno.EIO), error
        if mounted():
            command('umount', '--lazy', '--no-canonicalize', mountpoint)
        assert inspect_queue() == before
        remount(read_only=True)
        assert_exact(initial)
        export()
        print(f'packed selected page damage: EIO, all selectors unchanged, exact cold queue and files ({len(before["pages"])} pages)', flush=True)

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
            if arm in ('shared', 'stable', 'window', 'fused', 'one-read', 'posted', 'pair'):
                worker = start_worker()
            owner = mount_tide()
        assert command('findmnt', '-nr', '-M', mountpoint, '-o', 'FSTYPE') == ('zfs' if zfs else 'fuse')
        initial = {f'f{i:03}': payload(i, 0) for i in range(count)}
        for path, body in initial.items():
            write_file(mountpoint / path, body)
        sync_directory(mountpoint)
        if zfs:
            command('zfs', 'snapshot', f'{name}@before')
        else:
            command(cli, 'snapshot', 'create', f'{name}@before')
        export()
        before = inspect_queue() if damage else None
        remount(hosted=True)
        assert_exact(initial)
        if damage:
            assert 0 < len(before['pages']) <= 32
            refuse_bad_page(before)
            sys.exit(0)
        second = {}
        writes, syncs = [], []
        steal = guest_steal_ticks()
        cpu = user_cpu()
        trace_start = worker_log.stat().st_size if trace_pair and worker is not None else 0
        begin = start_phase()
        items = list(initial.items())
        width = 2 if two_ready else 1
        sync_by_position = [[] for _ in range(width)]
        for first in range(0, len(items), width):
            with contextlib.ExitStack() as opened:
                group = []
                for path, body in items[first:first + width]:
                    replacement = payload(path, 1)[:page_size]
                    writer = opened.enter_context((mountpoint / path).open('r+b', buffering=0))
                    start = time.monotonic_ns()
                    assert os.pwrite(writer.fileno(), replacement, edit_at) == page_size
                    writes.append(time.monotonic_ns() - start)
                    group.append(writer)
                    second[path] = body[:edit_at] + replacement + body[edit_at + page_size:]
                for position, writer in enumerate(group):
                    start = time.monotonic_ns()
                    os.fsync(writer.fileno())
                    elapsed = time.monotonic_ns() - start
                    syncs.append(elapsed)
                    sync_by_position[position].append(elapsed)
        sync_directory(mountpoint)
        active = phase(begin)
        trace_end = worker_log.stat().st_size if trace_pair and worker is not None else 0
        cpu_used = {key: t - cpu[key] for key, t in user_cpu().items()}
        steal = guest_steal_ticks() - steal
        drain = start_phase()
        export()
        drained, total = phase(drain), phase(begin)
        markers = []
        ordinary = []
        fused_appends = []
        mapping_phases = {}
        phase_samples = {}
        reclaim = []
        if not zfs:
            evidence = log.read_text()
            reclaim_phases = ('reclaim_verify_selected_pages', 'reclaim_encode_candidate')
            latest = {}
            paired_reclaim_phases = {phase_name: [] for phase_name in reclaim_phases}
            if trace_pair and arm == 'pair':
                for line in evidence.splitlines():
                    if line.startswith('TIDEFS_MAPPING_RECLAIM_PACK '):
                        latest['reclaim'] = dict((k, int(v)) for k, v in (part.split('=') for part in line.split()[1:]))
                    elif line.startswith('TIDEFS_MAPPING_PHASE '):
                        _, phase_name, *times = line.split()
                        if phase_name in paired_reclaim_phases:
                            latest[phase_name] = [int(value.split('=')[1]) for value in times]
                        elif phase_name == 'plan_reclaim_queue':
                            reclaim.append(latest['reclaim'])
                            for phase_name in reclaim_phases:
                                paired_reclaim_phases[phase_name].append(latest[phase_name])
                            latest.clear()
                assert len(reclaim) == count // 2, reclaim
                if packed:
                    assert all(0 < row['selected'] <= 32 for row in reclaim), reclaim
            else:
                assert 'TIDEFS_MAPPING_RECLAIM_PACK ' not in evidence
            markers = [int(x.rsplit('=', 1)[1]) for x in evidence.splitlines() if x.startswith('TIDEFS_MAPPING_RENEWAL stable ')]
            ordinary = [x for x in evidence.splitlines() if x.startswith('TIDEFS_MAPPING_RENEWAL ordinary ')]
            assert len(markers) == (count if arm in ('stable', 'window') or (two_ready and arm == 'posted') else 0)
            if arm == 'window' or (two_ready and arm == 'posted'):
                assert not any(markers[1:]), markers
            fused_appends = [dict((key, int(value)) for key, value in (item.split('=') for item in row.split()[1:]))
                             for row in evidence.splitlines() if row.startswith('TIDEFS_MAPPING_FUSED funded=')]
            expected_fused = count // 2 if arm == 'pair' else 0 if two_ready else count if arm in ('fused', 'one-read', 'posted') else 0
            assert len(fused_appends) == expected_fused, evidence
            assert all(row['append'] + row['marker'] <= row['funded'] for row in fused_appends)
            worker_trace = b''
            if trace_pair:
                with worker_log.open('rb') as data:
                    data.seek(trace_start)
                    worker_trace = data.read(trace_end - trace_start)
            for line in (evidence + worker_trace.decode()).splitlines():
                if line.startswith('TIDEFS_MAPPING_PHASE '):
                    _, phase_name, duration, *cpu_time = line.split()
                    wall_ns = int(duration.removeprefix('ns='))
                    mapping_phases.setdefault(phase_name, []).append(wall_ns)
                    if trace_pair:
                        cpu_ns = int(cpu_time[0].removeprefix('cpu_ns=')) if cpu_time else None
                        # Linux thread accounting and the guest monotonic clock
                        # have different update boundaries. Keep both readings.
                        assert cpu_ns is None or cpu_ns >= 0, line
                        phase_samples.setdefault(phase_name, []).append([wall_ns, cpu_ns])
            if arm in ('fused', 'one-read', 'posted', 'pair'):
                assert not any(row['marker'] for row in fused_appends[1:]), fused_appends
            if trace_pair:
                commits = count // 2
                wanted = dict.fromkeys(('read_changed_chunk', 'read_retained_for_birth', 'encode_and_fund_mapping'), count)
                wanted.update(owner_close_commit_group=commits)
                if arm == 'pair':
                    wanted.update(dict.fromkeys((
                        'owner_pair_shape', 'owner_materialize_peer', 'materialize_and_prepare_sync',
                        'prepare_commit_accounting', 'sign_and_stage_filesystem', 'plan_reclaim_queue',
                        'raw_checkpoint_quote', 'append_and_prepare_barrier', 'raw_batch_prepare_and_readback',
                        'owner_hosted_post_prefix', 'owner_hosted_prefix_readback', 'owner_hosted_dependency_readback',
                        'owner_hosted_post_selector', 'posted_to_collected_selector', 'install_selected_and_sync_tail',
                        'worker_prefix_validate', 'worker_prefix_write', 'worker_prefix_barrier',
                        'worker_selector_write', 'worker_selector_barrier_and_readback'), commits))
                    wanted['verify_mapping_for_signer'] = count
                    phase_samples.update(paired_reclaim_phases)
                    wanted.update(dict.fromkeys(reclaim_phases, commits))
                else:
                    wanted['owner_serial_mapping_seal'] = count
                for phase_name, expected_count in wanted.items():
                    assert len(phase_samples.get(phase_name, [])) == expected_count, (
                        phase_name, expected_count, {p: len(v) for p, v in phase_samples.items()})
                mapping_phases = {phase_name: median_p95([wall for wall, _ in phase_samples[phase_name]])
                                  for phase_name in wanted}
            elif arm in ('fused', 'one-read', 'posted', 'pair') and record_phases:
                expected_phases = set(
                    'read_changed_chunk read_retained_for_birth encode_and_fund_mapping materialize_and_prepare_sync '
                    'prepare_commit_accounting verify_mapping_for_signer sign_and_stage_filesystem plan_reclaim_queue '
                    'raw_checkpoint_quote append_and_prepare_barrier readback_raw_prefix raw_batch_prepare_and_readback '
                    'verify_and_post_selector posted_to_collected_selector install_selected_and_sync_tail'.split())
                for extra in ('reclaim_verify_selected_pages', 'reclaim_encode_candidate'):
                    mapping_phases.pop(extra, None)
                assert set(mapping_phases) == expected_phases, mapping_phases
                assert all(len(samples) == count for samples in mapping_phases.values()), mapping_phases
                mapping_phases = {name: median_p95(samples) for name, samples in mapping_phases.items()}
            else:
                assert not mapping_phases
            assert evidence.count('TIDEFS_SMALL_MAP funded=') == (count if arm in ('stable', 'window', 'fused', 'one-read', 'posted', 'pair') else 0)
            expected_solo = count if arm in ('stable', 'window') or (two_ready and arm == 'posted') else 0
            assert evidence.count('TIDEFS_SMALL_MAP sealed leaf=') == expected_solo, evidence
            assert evidence.count(' pair_barriers=1') == expected_solo, evidence
        remount(read_only=True)
        assert_exact(second)
        if zfs:
            export()
            remount()
            assert command('zfs', 'list', '-H', '-t', 'snapshot', '-o', 'name', '-r', name) == f'{name}@before'
            # Use an explicit read-only clone: .zfs snapshot automount is
            # not a usable byte oracle in this private mount namespace.
            snapshot = root / 'snapshot'
            snapshot.mkdir()
            clone = f'{name}/verification'
            command('zfs', 'clone', '-o', 'readonly=on', '-o', f'mountpoint={snapshot}', f'{name}@before', clone)
            try:
                assert snapshot.is_mount() and os.statvfs(snapshot).f_flag & os.ST_RDONLY
                assert sorted(p.name for p in snapshot.iterdir()) == sorted(initial)
                for path, want in initial.items():
                    assert (snapshot / path).read_bytes() == want, path
            finally:
                command('zfs', 'destroy', clone)
            export()
        else:
            export()
            with log.open('ab') as out:
                owner = sp.Popen([cli, 'snapshot', 'export', f'{name}@before', mountpoint, '--devices', disk],
                                 stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=env)
            deadline = time.monotonic() + 15
            while not mounted():
                assert owner.poll() is None and time.monotonic() < deadline, log.read_text()
                time.sleep(.02)
            assert os.statvfs(mountpoint).f_flag & os.ST_RDONLY
            assert_exact(initial)
            command('umount', '--no-canonicalize', mountpoint)
            assert owner.wait(timeout=15) == 0
        print(json.dumps(dict(arm='pair-packed' if packed else arm, round=round_id, files=count, file_bytes=size, edited_bytes=page_size,
                              exact=True, ready_width=width, active=active, export=drained, total=total,
                              funded_marker_barriers=markers, ordinary_renewals=ordinary, fused_appends=fused_appends, mapping_phases=mapping_phases,
                              process_cpu_s=cpu_used, guest_steal_ticks=steal,
                              write_median_p95_ns=median_p95(writes), sync_median_p95_ns=median_p95(syncs), sync_by_position_ns=sync_by_position,
                              phase_samples_ns=phase_samples, reclaim=reclaim)), flush=True)
    except BaseException:
        if log.exists():
            print(log.read_text(), file=sys.stderr)
        raise
    finally:
        stop(worker)
        if imported:
            command('zpool', 'export', name)
        stop(owner)
        if mounted():
            command('umount', '--lazy', '--no-canonicalize', mountpoint)
        assert disk.stat().st_rdev == disk_id
        assert command('losetup', '-n', '-O', 'BACK-FILE', disk) == str(member)
        command('losetup', '-d', disk)
