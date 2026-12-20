#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare warm reads after or during a scan on mounted carriers."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack, nullcontext
import ctypes
import errno
import importlib.util
import json
import mmap
from multiprocessing import get_context
import os
from pathlib import Path
import random
import subprocess as sp
import tempfile
from threading import Barrier
from time import perf_counter_ns, sleep


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


from simultaneous import check_status, checked_pread, latency, overlap

HERE = Path(__file__).resolve().parent
scan = load('owner_scan', HERE / 'run.py')
reference = load('writable_reference', HERE.parent / 'local-read-progress' / 'writable-reopen-reference.py')
CARRIERS = ('tidefs', 'openzfs', 'ceph-fuse', 'ceph-kernel')
CEPH_BUDGET_ARM = 'ceph-fuse-16m'
DATASET_BYTES = 16 << 20
LENGTHS = (scan.HOT, scan.MAX_SCAN)
OVERLAP_MODES = ('idle', 'same-pool')
WARM_ADVICE_MODES = ('discard-warm', 'keep-warm')
HOT_PASSES = 9
WARM_INTERVAL_NS = 2_000_000
PACED_SCAN_HZ = 100
PACED_WARM_HZ = 300
SWITCH_SETS = (63, scan.HOT)
SWITCH_KEYS = ('hits', 'misses', 'miss_requested_bytes', 'fills', 'fill_bytes',
               'evictions', 'evicted_bytes', 'scan_bypasses', 'sibling_grants')
SWITCH_ADVICE = ('discard', 'keep')
SWITCH_RECLAIM = ('no-reclaim', 'reclaim')
SWITCH_MEMORY_HIGH = ('unlimited', 'memory-high')
RECLAIM_BYTES = 8 << 20


def verify(root):
    for i in range(scan.HOT + scan.MAX_SCAN):
        assert (root / f'entry-{i}').read_bytes() == scan.data(i), (root, i)


@contextmanager
def tidefs_mount(pool, tag, read_only=False):
    options = ('--read-only',) if read_only else ('--options', 'noatime')
    pool.mount(tag, *options)
    try:
        yield pool.mnt
    finally:
        pool.export()


@contextmanager
def zfs_mount(pool, member, point, read_only=False):
    options = ('-o', 'readonly=on') if read_only else ()
    scan.zpool('import', '-d', member, '-o', 'cachefile=none', *options, pool)
    try:
        yield point
    finally:
        reference.export_zfs(pool, point)


def ceph_config(socket):
    out = sp.check_output(['ceph', '--admin-daemon', str(socket), 'config', 'get', 'client_oc_size'],
                          text=True, timeout=12)
    return int(json.loads(out)['client_oc_size'])


def cpu_ticks():
    # guest and guest_nice duplicate time already counted in user and nice.
    _, *fields = Path('/proc/stat').read_text().splitlines()[0].split()
    ticks = list(map(int, fields[:8]))
    return sum(ticks), ticks[7]


def offer(origin, index, rate):
    return origin + index * 1_000_000_000 // rate


def paced_reads(readers, bodies, indices, origin, rate):
    intervals = []
    for slot, i in enumerate(indices):
        delay = offer(origin, slot, rate) - perf_counter_ns()
        if delay > 0:
            sleep(delay / 1e9)
        intervals.append(checked_pread(readers[i], bodies[i]))
    return intervals


def paced_scanner(connection, unused, readers, bodies):
    unused.close()
    with connection:
        connection.send(os.getpid())
        origin = connection.recv()
        reads = paced_reads(readers, bodies, range(scan.HOT, len(bodies)), origin, PACED_SCAN_HZ)
        # Do not serialize results while the warm process is still reading.
        connection.recv()
        connection.send(reads)


def paced_pair(readers, bodies, hot, count, *, scan_delay_ns=0):
    if not count:
        origin = perf_counter_ns()
        return origin, paced_reads(readers, bodies, hot, origin, PACED_WARM_HZ), [], None
    # Fork before starting the clocks. Warm and cold files have separate
    # open descriptors, and pread never changes the file offset.
    ctx = get_context('fork')
    parent, child = ctx.Pipe()
    with parent, child:
        peer = ctx.Process(target=paced_scanner, args=(child, parent, readers, bodies))
        peer.start()
        child.close()
        try:
            assert parent.poll(15), 'scanner startup timed out'
            process_id = parent.recv()
            assert process_id == peer.pid and process_id != os.getpid()
            origin = perf_counter_ns() + 50_000_000
            parent.send(origin + scan_delay_ns)
            warm = paced_reads(readers, bodies, hot, origin, PACED_WARM_HZ)
            parent.send(None)
            assert parent.poll(30), 'scanner completion timed out'
            cold = parent.recv()
            peer.join(10)
            assert peer.exitcode == 0, peer.exitcode
        finally:
            if peer.is_alive():
                peer.kill()
                peer.join(10)
            assert not peer.is_alive(), peer.pid
            peer.close()
    return origin, warm, cold, process_id


def schedule_stats(intervals, origin, rate):
    issued = [(offer(origin, i, rate), begin) for i, (begin, _) in enumerate(intervals)]
    completions = [(due, finish) for (due, _), (_, finish) in zip(issued, intervals, strict=True)]
    assert all(begin >= due for due, begin in issued)
    late = sum(finish > offer(origin, i + 1, rate) for i, (_, finish) in enumerate(intervals))
    return dict(rate_hz=rate, late_slots=late, issue_delay=latency(issued), completion=latency(completions))


def measure_overlap(root, carrier, trial, mode, stats, paced_process=False):
    count = 0 if mode == 'idle' else scan.MAX_SCAN
    paced = mode in WARM_ADVICE_MODES
    bodies = [scan.data(i) for i in range(scan.HOT + count)]
    hot = list(range(scan.HOT))
    random.Random(420 + trial).shuffle(hot)
    gate = Barrier(2, timeout=30) if count and not paced_process else None
    with ExitStack() as stack:
        readers = [stack.enter_context((root / f'entry-{i}').open('rb', buffering=0))
                   for i in range(len(bodies))]
        for reader in readers:
            os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
        for _ in range(3):
            for i in hot:
                checked_pread(readers[i], bodies[i])
        before = stats()
        ticks, steal = cpu_ticks()

        def read(indices, *, warm=False):
            if gate is not None:
                gate.wait()
            start = perf_counter_ns()
            if not (paced and warm):
                intervals = [checked_pread(readers[i], bodies[i]) for i in indices]
                return intervals, start, perf_counter_ns() - start
            intervals = []
            for slot, i in enumerate(indices):
                delay = start + slot * WARM_INTERVAL_NS - perf_counter_ns()
                if delay > 0:
                    sleep(delay / 1e9)
                intervals.append(checked_pread(readers[i], bodies[i], discard=mode == 'discard-warm'))
            return intervals, start, perf_counter_ns() - start

        if paced_process:
            origin, warm, cold, peer_pid = paced_pair(readers, bodies, hot * HOT_PASSES, count)
            assert (len(warm), len(cold)) == (len(hot) * HOT_PASSES, count)
            warm_ns = warm[-1][1] - origin
            scan_ns = cold[-1][1] - origin if cold else 0
        elif gate is None:
            warm, warm_start, warm_ns = read(hot * HOT_PASSES)
            cold, scan_ns = [], 0
        else:
            with ThreadPoolExecutor(max_workers=2) as workers:
                scanner = workers.submit(read, range(scan.HOT, len(bodies)))
                foreground = workers.submit(read, hot * HOT_PASSES, warm=True)
                warm, warm_start, warm_ns = foreground.result()
                cold, _, scan_ns = scanner.result()
        later, later_steal = cpu_ticks()
        after = stats()

    both = overlap(warm, cold)
    cold_both = overlap(cold, warm)
    minimum_overlap = 32 if paced else scan.HOT
    assert not count or paced_process or min(len(both), len(cold_both)) >= minimum_overlap, (
        carrier, trial, mode, len(both), len(cold_both))
    counters = {key: after[key] - before[key] for key in after
                if key not in ('size', 'c', 'c_min', 'c_max', 'whole_files', 'windows', 'two_chance_bytes',
                               'retained_bytes')}
    assert all(v >= 0 for v in counters.values()), (before, after)
    if carrier == 'tidefs':
        assert (before['whole_files'], before['windows'], before['two_chance_bytes']) == (
            scan.HOT, 0, scan.HOT * scan.WIDTH), before
        assert before['retained_bytes'] <= DATASET_BYTES < before['retained_bytes'] + scan.WIDTH
        assert before['retained_bytes'] == after['retained_bytes'], (before, after)
        assert counters['misses'] == counters['scan_bypasses'] == count, counters
        if mode != 'keep-warm':
            assert counters['hits'] >= len(warm), counters
            assert counters['hit_bytes'] >= len(warm) * scan.WIDTH - scan.WIDTH, counters
        assert not any(counters[k] for k in ('fills', 'evictions', 'sibling_grants')), counters
    schedule = {}
    if paced_process:
        if cold:
            assert max(warm[0][0], cold[0][0]) < min(warm[-1][1], cold[-1][1]), (warm, cold)
        schedule['warm_process'] = os.getpid()
        schedule['scan_process'] = peer_pid
        schedule['warm_schedule'] = schedule_stats(warm, origin, PACED_WARM_HZ)
        schedule['scan_schedule'] = schedule_stats(cold, origin, PACED_SCAN_HZ) if cold else None
    elif paced:
        # Use the common launch schedule, including accumulated lateness and advice.
        schedule['warm_interval_ns'] = WARM_INTERVAL_NS
        schedule['warm_scheduled'] = latency([
            (warm_start + slot * WARM_INTERVAL_NS, end)
            for slot, (_, end) in enumerate(warm)
        ])
    print(json.dumps(dict(carrier=carrier, trial=trial, mode=mode, warm_reads=len(warm), scan_reads=len(cold),
                          warm_ns=warm_ns, scan_ns=scan_ns, warm=latency(warm), scan=latency(cold),
                          warm_overlapping=len(both), scan_overlapping=len(cold_both), warm_overlap=latency(both),
                          cpu_ticks=later - ticks, steal_ticks=later_steal - steal,
                          counters=counters, before=before, after=after, **schedule)), flush=True)


def switch_stats(pool):
    cache = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-only', '--json'))['mounted_read_cache']
    assert cache['dataset_limit_bytes'] == DATASET_BYTES
    assert cache['sampling']['sampled_mounts'] == 1 and cache['sampling']['unavailable_mounts'] == 0
    return {key: cache['activity'][key] for key in SWITCH_KEYS} | {
        key: cache[key] for key in ('retained_bytes', 'limit_bytes', 'dataset_limit_bytes')
    }


class FilePageResidency:
    def __init__(self):
        libc = ctypes.CDLL(None, use_errno=True)
        self.map = libc.mmap
        self.map.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int,
                             ctypes.c_int, ctypes.c_long)
        self.map.restype = ctypes.c_void_p
        self.unmap = libc.munmap
        self.unmap.argtypes = (ctypes.c_void_p, ctypes.c_size_t)
        self.mincore = libc.mincore
        self.mincore.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_ubyte))
        self.pages = scan.WIDTH // os.sysconf('SC_PAGE_SIZE')
        self.vector = (ctypes.c_ubyte * self.pages)()

    def count(self, reader):
        # Map without accessing file data. Unmap before advice or pread.
        address = self.map(None, scan.WIDTH, 0, mmap.MAP_SHARED, reader.fileno(), 0)
        if address == ctypes.c_void_p(-1).value:
            raise OSError(ctypes.get_errno(), 'mmap for mincore', reader.name)
        try:
            if self.mincore(address, scan.WIDTH, self.vector) != 0:
                raise OSError(ctypes.get_errno(), 'mincore', reader.name)
        finally:
            if self.unmap(address, scan.WIDTH) != 0:
                raise OSError(ctypes.get_errno(), 'munmap after mincore', reader.name)
        return sum(byte & 1 for byte in self.vector)


def keyed_counts(path):
    return {key: int(value) for key, value in map(str.split, path.read_text().splitlines())}


@contextmanager
def charge_reader(group, original):
    pid = str(os.getpid())
    (group / 'cgroup.procs').write_text(pid)
    try:
        assert (group / 'cgroup.procs').read_text().split() == [pid]
        yield
    finally:
        (original / 'cgroup.procs').write_text(pid)
        assert not (group / 'cgroup.procs').read_text().strip()


def reclaim_snapshot(group, probe, readers, sets):
    mem = keyed_counts(group / 'memory.stat')
    return dict(file_bytes=mem['file'], scanned=mem['pgscan'], reclaimed=mem['pgsteal'],
                events=keyed_counts(group / 'memory.events.local'),
                resident_pages=[sum(probe.count(readers[i]) for i in indices) for indices in sets])


def pressure_snapshot(group, probe, readers, sets):
    snap = reclaim_snapshot(group, probe, readers, sets)
    snap['current_bytes'] = int((group / 'memory.current').read_text())
    return snap


def reclaim_boundary(group, probe, readers, sets, enabled):
    before = reclaim_snapshot(group, probe, readers, sets)
    assert not (group / 'cgroup.procs').read_text().strip()
    result = 'not-requested'
    if enabled:
        try:
            (group / 'memory.reclaim').write_text(f'{RECLAIM_BYTES} swappiness=0')
        except OSError as error:
            if error.errno != errno.EAGAIN:
                raise
            result = 'short'
        else:
            result = 'ok'
    after = reclaim_snapshot(group, probe, readers, sets)
    assert before['events'] == after['events'] and not any(after['events'].values()), after
    return dict(requested_bytes=RECLAIM_BYTES if enabled else 0, result=result,
                before=before, after=after)


def observe_switch_reads(probe, readers, bodies, indices, origin, discard):
    observed = {stage: [0] * (probe.pages + 1)
                for stage in ('before_advice', 'before_read', 'after_read')}
    for slot, i in enumerate(indices):
        delay = offer(origin, slot, PACED_WARM_HZ) - perf_counter_ns()
        if delay > 0:
            sleep(delay / 1e9)
        reader = readers[i]
        before = probe.count(reader)
        if discard:
            os.posix_fadvise(reader.fileno(), 0, scan.WIDTH, os.POSIX_FADV_DONTNEED)
        ready = probe.count(reader) if discard else before
        checked_pread(reader, bodies[i], discard=False)
        observed['before_advice'][before] += 1
        observed['before_read'][ready] += 1
        observed['after_read'][probe.count(reader)] += 1
    return observed


def measure_switch(root, carrier, trial, count, stats, advice=None):
    bodies = [scan.data(i) for i in range(2 * count)]
    sets = [list(range(start, start + count)) for start in (0, count)]
    rng = random.Random(420 + trial)
    for group in sets:
        rng.shuffle(group)
    gauges = ('retained_bytes', 'limit_bytes', 'dataset_limit_bytes', 'size', 'c', 'c_min', 'c_max')
    phases = []
    probe = FilePageResidency() if advice is not None else None
    discard = advice is None or advice == 'discard'
    pressure = advice in SWITCH_MEMORY_HIGH
    group = boundary = None
    with ExitStack() as stack:
        if advice in SWITCH_RECLAIM or pressure:
            cgroups = Path('/sys/fs/cgroup')
            original, = (line.removeprefix('0::/').strip() for line in Path('/proc/self/cgroup').read_text().splitlines()
                         if line.startswith('0::/'))
            assert 'memory' in (cgroups / 'cgroup.subtree_control').read_text().split()
            group = Path(tempfile.mkdtemp(prefix='tidefs-workset-reader-', dir=cgroups))
            stack.callback(group.rmdir)
            if pressure:
                # Set the threshold before any reads can charge this group.
                high = str((12 if count == 63 else 24) << 20) if advice == 'memory-high' else 'max'
                (group / 'memory.high').write_text(high)
                assert (group / 'memory.high').read_text().strip() == high
        charge_reads = (lambda: charge_reader(group, cgroups / original)) if group is not None else nullcontext
        readers = [stack.enter_context((root / f'entry-{i}').open('rb', buffering=0))
                   for i in range(len(bodies))]
        for reader in readers:
            if not pressure:
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            if probe is not None:
                assert os.fstat(reader.fileno()).st_uid == os.geteuid(), reader.name
        with charge_reads():
            for _ in range(2):
                for i in sets[0]:
                    checked_pread(readers[i], bodies[i], discard=discard)
        before = stats()
        if pressure:
            primed = pressure_snapshot(group, probe, readers, sets)
        for epoch, cohort in enumerate((0, 1, 0, 1)):
            for pass_index in range(1 if epoch == 0 else 3):
                if advice in SWITCH_RECLAIM and epoch == 2 and pass_index == 0:
                    boundary = reclaim_boundary(group, probe, readers, sets, advice == 'reclaim')
                with charge_reads():
                    origin = perf_counter_ns() + 10_000_000
                    ticks, steal = cpu_ticks()
                    if probe is None:
                        reads = paced_reads(readers, bodies, sets[cohort], origin, PACED_WARM_HZ)
                    else:
                        observation = dict(file_page_histograms=observe_switch_reads(
                            probe, readers, bodies, sets[cohort], origin, discard))
                    later, later_steal = cpu_ticks()
                after = stats()
                counters = {key: after[key] - before[key] for key in after if key not in gauges}
                assert all(value >= 0 for value in counters.values()), (before, after)
                if carrier == 'tidefs' and discard:
                    assert counters['hits'] + counters['misses'] == count, counters
                    assert counters['miss_requested_bytes'] == counters['misses'] * scan.WIDTH, counters
                    assert after['retained_bytes'] <= after['dataset_limit_bytes'] and counters['sibling_grants'] == 0
                    if epoch == 0:
                        assert counters['hits'] == count and counters['evictions'] == 0, counters
                if probe is None:
                    observation = dict(syscall=latency(reads),
                                       schedule=schedule_stats(reads, origin, PACED_WARM_HZ))
                if pressure:
                    observation['reader_memory'] = pressure_snapshot(group, probe, readers, sets)
                phases.append(dict(epoch=epoch, cohort=cohort, pass_index=pass_index + 1,
                                   reads=count, **observation, counters=counters,
                                   gauges={key: after[key] for key in gauges if key in after},
                                   cpu_ticks=later - ticks, steal_ticks=later_steal - steal))
                before = after
        if probe is not None:
            # Fault a separate file after the experiment to distinguish an
            # empty page cache from an observer that always reports zero.
            with (root / f'entry-{scan.HOT + scan.MAX_SCAN - 1}').open('rb', buffering=0) as control:
                assert os.fstat(control.fileno()).st_uid == os.geteuid(), control.name
                before_fault = probe.count(control)
                with mmap.mmap(control.fileno(), scan.WIDTH, access=mmap.ACCESS_READ) as mapped:
                    assert mapped[:] == scan.data(scan.HOT + scan.MAX_SCAN - 1)
                after_fault = probe.count(control)
                assert before_fault == 0 and after_fault == probe.pages, (carrier, before_fault, after_fault)
                control_pages = [before_fault, after_fault]
                if not pressure:
                    os.posix_fadvise(control.fileno(), 0, scan.WIDTH, os.POSIX_FADV_DONTNEED)
                    control_pages.append(probe.count(control))
    extra = dict(advice=advice, mapped_control_pages=control_pages) if probe is not None else {}
    if pressure:
        extra['reader_memory_high'] = dict(bytes=None if high == 'max' else int(high), primed=primed)
    elif group is not None:
        assert boundary is not None
        extra['reader_reclaim'] = boundary
    print(json.dumps(dict(carrier=carrier, trial=trial, set_files=count, width=scan.WIDTH,
                          checked_prime_reads=2 * count, phases=phases, **extra)), flush=True)


def run(cli, runtime, rounds, overlap_modes, reverse, ceph_budget, paced_process, workset_switch,
        switch_diagnostic):
    scan.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    assert not scan.zpool('list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='rotated-owner-scan-', dir=runtime) as scratch, ExitStack() as cleanup:
        work = Path(scratch)
        pool = scan.Pool(cli, work / 'tidefs', b'x')
        cleanup.callback(pool.close)
        with pool.member.open('xb') as f:
            f.truncate(1 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        with tidefs_mount(pool, 'seed') as mounted:
            scan.seed(mounted / 'scan')
        zfs_dir, fuse_point, kernel_point = (work / name for name in ('zfs', 'ceph-fuse', 'ceph-kernel'))
        for path in (zfs_dir, fuse_point, kernel_point):
            path.mkdir()
        with reference.reference(zfs_dir) as (zfs, member, zfs_point):
            scan.seed(zfs_point / 'scan')
        with reference.ceph_mount(runtime, fuse_point, kernel=False, writable=True) as mounted:
            scan.seed(mounted / 'scan')
        modes = SWITCH_SETS if workset_switch else overlap_modes or LENGTHS
        carriers = CARRIERS + ((CEPH_BUDGET_ARM,) if ceph_budget or workset_switch else ())
        if reverse:
            carriers = carriers[::-1]
        for trial in range(rounds):
            order = modes[::-1] if bool(trial % 2) != reverse else modes
            for i, mode in enumerate(order):
                slot = modes.index(mode) if overlap_modes or workset_switch else i
                shift = (trial + 2 * slot) % (len(carriers) if workset_switch else len(CARRIERS))

                def measure(root, carrier, stats, advice):
                    if workset_switch:
                        measure_switch(root / 'scan', carrier, trial, mode, stats, advice)
                    elif overlap_modes:
                        measure_overlap(root / 'scan', carrier, trial, mode, stats, paced_process)
                    else:
                        scan.measure(root / 'scan', carrier, trial, mode, stats,
                                     verify_protection=carrier == 'tidefs', verify_reuse=False)

                for carrier in carriers[shift:] + carriers[:shift]:
                    advice_order = (None,)
                    if switch_diagnostic:
                        modes_for_carrier = switch_diagnostic
                        advice_order = modes_for_carrier[::-1] if bool(trial % 2) != reverse else modes_for_carrier
                    for advice in advice_order:
                        if carrier == 'tidefs':
                            with tidefs_mount(pool, f'{trial}-{mode}' if advice is None else f'{trial}-{mode}-{advice}') as mounted:
                                def stats():
                                    if workset_switch:
                                        return switch_stats(pool)
                                    if overlap_modes:
                                        status = pool.status()
                                        if ceph_budget:
                                            assert status['mounted_read_cache']['dataset_limit_bytes'] == DATASET_BYTES
                                        report = check_status(status)
                                        assert report is not None
                                        return report
                                    return scan.tide_stats(pool)
                                assert stats()['retained_bytes'] == 0
                                measure(mounted, carrier, stats, advice)
                        elif carrier == 'openzfs':
                            with zfs_mount(zfs, member, zfs_point) as mounted:
                                measure(mounted, carrier, scan.arc_stats, advice)
                        else:
                            kernel = carrier == 'ceph-kernel'
                            point = kernel_point if kernel else fuse_point
                            target = DATASET_BYTES if carrier == CEPH_BUDGET_ARM else None
                            with reference.ceph_mount(runtime, point, kernel=kernel, object_cache_bytes=target) as mounted:
                                socket = runtime / 'client.bench.asok'
                                if not kernel:
                                    assert socket.is_socket(), socket
                                    scope = ({'set_files': mode} if workset_switch else
                                             {'mode': mode} if overlap_modes else {'scan_files': mode})
                                    observed = ceph_config(socket)
                                    if ceph_budget or workset_switch:
                                        assert observed == (target if target is not None else 200 << 20), observed
                                    print(json.dumps(dict(carrier=carrier, trial=trial, **scope,
                                                          client_oc_size=observed)), flush=True)
                                measure(mounted, carrier, (lambda: {}) if kernel else (lambda: scan.ceph_stats(socket)), advice)
        with tidefs_mount(pool, 'verify', read_only=True) as mounted:
            verify(mounted / 'scan')
        with zfs_mount(zfs, member, zfs_point, read_only=True) as mounted:
            verify(mounted / 'scan')
        for point, kernel in ((fuse_point, False), (kernel_point, True)):
            with reference.ceph_mount(runtime, point, kernel=kernel) as mounted:
                verify(mounted / 'scan')
        if ceph_budget or workset_switch:
            with reference.ceph_mount(runtime, fuse_point, kernel=False, object_cache_bytes=DATASET_BYTES) as mounted:
                assert ceph_config(runtime / 'client.bench.asok') == DATASET_BYTES
                verify(mounted / 'scan')
    assert not scan.zpool('list', '-H', '-o', 'name')
    print(json.dumps(dict(verified_files=len(carriers) * (scan.HOT + scan.MAX_SCAN))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('ceph_runtime', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    group = parser.add_mutually_exclusive_group()
    group.add_argument('--overlap', action='store_const', const=OVERLAP_MODES, dest='overlap_modes',
                       help='compare an idle warm reader with a concurrent scan')
    group.add_argument('--ceph-budget', action='store_true',
                       help='include the idle and scan tests with a 16 MiB CephFS/FUSE object cache')
    group.add_argument('--warm-page-advice', action='store_const', const=WARM_ADVICE_MODES, dest='overlap_modes',
                       help='pace warm reads during a scan with and without warm page discard')
    group.add_argument('--workset-switch', action='store_true',
                       help='pace first and repeated passes over two alternating working sets')
    diagnostic = parser.add_mutually_exclusive_group()
    diagnostic.add_argument('--reader-reclaim', action='store_const', const=SWITCH_RECLAIM,
                            dest='switch_diagnostic',
                            help='pair reader-only reclaim with a no-reclaim control (no timing output)')
    diagnostic.add_argument('--page-residency', action='store_const', const=SWITCH_ADVICE,
                            dest='switch_diagnostic',
                        help='pair discarded and kept pages on fresh working-set mounts (no timing output)')
    diagnostic.add_argument('--reader-memory-high', action='store_const', const=SWITCH_MEMORY_HIGH,
                            dest='switch_diagnostic',
                            help='compare unadvised reads with and without a reader memory.high threshold')
    parser.add_argument('--reverse', action='store_true', help='reverse the starting workload and carrier list')
    parser.add_argument('--paced-process', action='store_true', help='pace warm and scan reads in separate processes')
    args = parser.parse_args()
    if args.switch_diagnostic and not args.workset_switch:
        parser.error('working-set diagnostics require --workset-switch')
    modes = OVERLAP_MODES if args.ceph_budget else args.overlap_modes
    if args.paced_process and modes != OVERLAP_MODES:
        parser.error('--paced-process requires --overlap or --ceph-budget')
    if args.reverse and not (modes or args.workset_switch):
        parser.error('--reverse requires --overlap, --ceph-budget, --warm-page-advice, or --workset-switch')
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.ceph_runtime.resolve(strict=True),
        args.rounds, modes, args.reverse, args.ceph_budget, args.paced_process, args.workset_switch,
        args.switch_diagnostic)
