#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Time verified aligned first reads on disposable single-member mounts."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import errno
import hashlib
import json
from math import ceil
import mmap
import os
import re
from pathlib import Path
import secrets
import shutil
import signal
import subprocess as sp
import tempfile
from threading import Barrier
import time

CHUNK = 128 << 10
ROWS = 16
MIB = 1 << 20


def command(*argv, env=None):
    p = sp.run(argv, env=env, text=True, capture_output=True, timeout=30)
    if p.returncode:
        raise RuntimeError((argv, p.returncode, p.stdout, p.stderr))
    return p.stdout.strip()


def ready(test, process):
    deadline = time.monotonic() + 10
    while not test():
        assert process.poll() is None and time.monotonic() < deadline, 'mount or service not ready'
        time.sleep(.025)


def stop(process):
    if process and process.poll() is None:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=10)
        except sp.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)


def cpu_ticks():
    with open('/proc/stat') as handle:
        return list(map(int, handle.readline().split()[1:9]))


def direct_counters(pool):
    stats = (Path('/proc/spl/kstat/zfs') / pool / 'iostats').read_text()
    return {row[0]: int(row[2]) for line in stats.splitlines()
            if (row := line.split()) and row[0] in ('direct_read_count', 'direct_read_bytes')}


def timed(rows, clients, trace=False, preopen=False, owner_gate=None):
    def start_reads():
        nonlocal started
        if owner_gate:
            (owner_gate / 'request').touch(exist_ok=False)
            deadline = time.monotonic() + 4
            while not (owner_gate / 'held').exists():
                assert time.monotonic() < deadline, 'owner hold not reached'
                time.sleep(.005)
        started = time.monotonic_ns()

    def finish_reads():
        nonlocal finished
        finished = time.monotonic_ns()
        if owner_gate:
            assert not (owner_gate / 'expired').exists(), 'hold expired before read completion'
            (owner_gate / 'release').touch(exist_ok=False)

    started = finished = None
    gate = Barrier(clients + 1, action=start_reads)
    closed = Barrier(clients, action=finish_reads) if preopen else None

    def read_batch(batch):
        samples = []
        with ExitStack() as cleanup, mmap.mmap(-1, CHUNK) as buf:
            if preopen:
                files = []
                for path, _ in batch:
                    fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
                    cleanup.callback(os.close, fd)
                    files.append(fd)
            else:
                files = [None] * len(batch)
            gate.wait(timeout=10)
            for fd, (path, data) in zip(files, batch):
                start = time.monotonic_ns()
                if fd is None:
                    fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
                opened = time.monotonic_ns()
                try:
                    assert os.preadv(fd, [buf], 0) == CHUNK
                    read = time.monotonic_ns()
                    assert buf[:] == data[:CHUNK], path
                    checked = time.monotonic_ns()
                except BlockingIOError as error:
                    if error.errno != errno.EAGAIN:
                        raise
                    samples.append(None)
                    continue
                finally:
                    if not preopen:
                        os.close(fd)
                samples.append((time.monotonic_ns() - start, opened - start, read - opened,
                                checked - read, 0 if preopen else time.monotonic_ns() - checked))
            if closed:
                closed.wait(timeout=6)
        return samples

    with ThreadPoolExecutor(clients) as pool:
        jobs = [pool.submit(read_batch, rows[i::clients]) for i in range(clients)]
        before = cpu_ticks()
        gate.wait(timeout=10)
        samples = [sample for job in jobs for sample in job.result(timeout=30)]
        elapsed = ((finished if preopen else time.monotonic_ns()) - started) / 1e9
        ticks = [a - b for a, b in zip(cpu_ticks(), before)]
    exact = [sample for sample in samples if sample is not None]
    result = {'exact_reads': len(exact), 'eagain_reads': len(samples) - len(exact)}
    if not trace:
        phases = ('file', 'open', 'pread', 'compare', 'close')
        result.update(p95_ms={key: sorted(point[i] for point in exact)[ceil(.95 * len(exact)) - 1] / 1e6
                              for i, key in enumerate(phases)} if exact else None,
                      sum_ms={key: sum(point[i] for point in exact) / 1e6 for i, key in enumerate(phases)},
                      steal_pct=100 * ticks[7] / max(1, sum(ticks)), operations=len(samples))
        # A partial batch is a failure, not a smaller throughput sample.
        result['MiB_s'] = CHUNK * len(exact) / (1 << 20) / elapsed if len(exact) == len(rows) else None
    return result


def sealed_frames(trace):
    pending = set()
    count = 0
    for line in trace.splitlines():
        tid, call = line.split(maxsplit=1)
        if 'F_ADD_SEALS,' in call:
            if call.endswith('<unfinished ...>'):
                assert tid not in pending
                pending.add(tid)
                continue
        elif call.startswith('<... fcntl resumed>') and tid in pending:
            pending.remove(tid)
        else:
            continue
        count += bool(re.search(r'\)\s+= 0$', call))
    assert not pending, 'truncated worker seal trace'
    return count


def run(args):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(Path('/sys/fs/fuse/connections').iterdir()), 'expected a disposable host'
    assert command('findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE') == 'tmpfs'
    assert not any(Path('/run/tidefs').iterdir())
    assert not command('zpool', 'list', '-Ho', 'name'), 'expected no imported ZFS pools'
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    use_units = args.mode == 'hosted-unit'
    env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(MIB if use_units or args.mode == 'native-large' else CHUNK)
    if use_units:
        env['TIDEFS_EXPERIMENT_CONTENT_UNITS'] = '1'
    if args.custody:
        env['TIDEFS_EXPERIMENT_HOST_READ_CUSTODY'] = '1'
    if args.reuse_worker_pipe:
        env['TIDEFS_EXPERIMENT_HOST_READ_SPLICE_REUSE'] = '1'
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='direct-read-', dir=args.scratch)))
        verifier = None
        verify_uid = 62045
        if args.async_verify:
            service = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='qa-verifier-', dir='/var/tmp')))
            service.chmod(0o711)
            install, endpoint = service / 'verifier', service / 'socket'
            shutil.copyfile(args.provider, install)
            install.chmod(0o755)
            endpoint.mkdir(mode=0o700)
            os.chown(endpoint, verify_uid, verify_uid)
            log = stack.enter_context((root / 'verifier.log').open('wb'))
            verify_cmd = ['setpriv', f'--reuid={verify_uid}', f'--regid={verify_uid}',
                          '--clear-groups', '--no-new-privs', install, endpoint, str(args.read_slots), '--verify']
            verifier = sp.Popen(verify_cmd, env=env, stdout=log, stderr=sp.STDOUT, start_new_session=True)
            stack.callback(stop, verifier)
            ready((endpoint / 'unit-verify').is_socket, verifier)
            status = Path(f'/proc/{verifier.pid}/status').read_text()
            assert f'Uid:\t{verify_uid}\t{verify_uid}\t{verify_uid}\t{verify_uid}' in status
            assert 'CapEff:\t0000000000000000' in status
        member, point, runtime = [root / part for part in ('member', 'mount', 'run')]
        owner_gate = root / 'owner-gate' if args.hold_owner else None
        if owner_gate:
            owner_gate.mkdir()
        point.mkdir()
        runtime.mkdir(mode=0o700)
        endpoint_name = 'manifest-read-custody' if args.custody else 'manifest-read'
        assert len(os.fsencode(runtime / endpoint_name)) < 108
        with member.open('xb') as image:
            os.posix_fallocate(image.fileno(), 0, 512 << 20)
        name = 'qadirect' + secrets.token_hex(5)
        rows = [(point / f'entry-{i:02}', hashlib.shake_256(f'direct-read:{i}'.encode()).digest(MIB))
                for i in range(ROWS)]
        owner = provider = None
        imported = False
        result = {'mode': args.mode, 'clients': args.clients, 'trace': args.trace is not None,
                  'phases': args.phases is not None, 'request_views': args.request_views,
                  'published_views': args.published_views, 'hold_owner': args.hold_owner,
                  'mapped': args.mapped, 'custody': args.custody,
                  'reuse_worker_pipe': args.reuse_worker_pipe,
                  'verifier_workers': args.read_slots if verifier else 0,
                  'preopen': args.preopen, 'workers': args.workers if args.mode != 'zfs' else 0, 'read_slots': args.read_slots if args.mode in ('hosted', 'hosted-unit') else 0}
        with (root / 'mount.log').open('wb') as log:
            def mount(*, hosted=False, readonly=False):
                options = ['--read-only'] if readonly else []
                config = dict(env)
                if hosted:
                    if verifier:
                        config.update(TIDEFS_EXPERIMENT_HOST_VERIFY_DIR=str(endpoint),
                                      TIDEFS_EXPERIMENT_HOST_VERIFY_PID=str(verifier.pid),
                                      TIDEFS_EXPERIMENT_HOST_VERIFY_UID=str(verify_uid))
                    if args.owner_loop:
                        config['TIDEFS_QA_OWNER_LOOP'] = '1'
                    if args.unit_touch:
                        config['TIDEFS_QA_UNIT_TOUCH'] = '1'
                    config['TIDEFS_EXPERIMENT_HOST_FILE_READ'] = str(runtime)
                    config['TIDEFS_EXPERIMENT_HOST_READ_WIDTH'] = str(args.read_slots)
                    if args.request_views:
                        config['TIDEFS_EXPERIMENT_HOST_REQUEST_VIEWS'] = 'published' if args.published_views else '1'
                        if args.published_views:
                            config['TIDEFS_EXPERIMENT_HOST_RENEW_ON_TRUNCATE'] = '1'
                    if owner_gate:
                        config['TIDEFS_QA_REQUEST_OWNER_GATE'] = str(owner_gate)
                    if use_units:
                        config['TIDEFS_EXPERIMENT_HOST_RECLAIM_JOIN'] = '1'
                    if args.mapped:
                        config['TIDEFS_EXPERIMENT_HOST_MAP_UNITS'] = '1'
                process = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                                    point, '-o', 'noatime', *options, '--devices', member],
                                   env=config, stdout=log, stderr=sp.STDOUT, start_new_session=True)
                try:
                    ready(lambda: os.path.ismount(point), process)
                    ready(lambda: sp.run([args.cli, 'pool', 'status', name], env=env, stdout=sp.DEVNULL,
                                         stderr=sp.DEVNULL, timeout=2).returncode == 0, process)
                    return process
                except BaseException:
                    stop(process)
                    raise

            def export_tide():
                command(args.cli, 'pool', 'export', name, env=env)
                assert owner.wait(timeout=15) == 0 and not os.path.ismount(point)

            def export_zfs():
                if os.path.ismount(point):
                    command('umount', '--no-canonicalize', point)
                command('zpool', 'export', name)

            try:
                if args.mode == 'zfs':
                    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
                            '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off', '-O', 'dedup=off',
                            '-O', 'recordsize=128K', '-O', 'sync=standard', name, member)
                    imported = True
                    assert str(member) in command('zpool', 'status', '-P', name)
                    assert Path('/sys/module/zfs/parameters/zfs_dio_enabled').read_text().strip() == '1'
                else:
                    command(args.cli, 'pool', 'create', name, '--no-mount', '--file-devices', '--devices', member, env=env)
                    owner = mount()
                for path, data in rows:
                    with path.open('xb', buffering=0) as writer:
                        assert writer.write(data) == len(data)
                        os.fsync(writer.fileno())
                fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
                if args.mode == 'zfs':
                    export_zfs()
                    imported = False
                    command('zpool', 'import', '-d', root, '-o', 'cachefile=none', name)
                    imported = True
                else:
                    export_tide()
                    provider_cmd = [args.provider, runtime, str(args.workers)]
                    if args.trace:
                        assert not args.trace.exists()
                        provider_cmd = ['strace', '-f', '-qq', '-xx', '-e', 'recvmsg,splice,fcntl,pipe2', '-o', args.trace, *provider_cmd]
                    with (root / 'worker.log').open('wb') as worker_log:
                        provider = sp.Popen(provider_cmd, env=env, stdout=worker_log, stderr=sp.STDOUT,
                                            start_new_session=True)
                    ready((runtime / endpoint_name).is_socket, provider)
                    owner = mount(hosted=args.mode in ('hosted', 'hosted-unit'))
                assert os.path.ismount(point)
                before = direct_counters(name) if imported else None
                log.flush()
                start = log.tell()
                result['first_read'] = timed(rows, args.clients, trace=args.trace is not None or args.phases is not None,
                                             preopen=args.preopen, owner_gate=owner_gate)
                drain = time.monotonic_ns()
                if before is not None:
                    result['zfs_dio'] = {field: value - before[field] for field, value in direct_counters(name).items()}
                    assert result['zfs_dio'] == {'direct_read_count': ROWS, 'direct_read_bytes': ROWS * CHUNK}, result
                if args.mode == 'zfs':
                    export_zfs()
                    result['active_export_ms'] = (time.monotonic_ns() - drain) / 1e6
                    imported = False
                    command('zpool', 'import', '-d', root, '-o', 'cachefile=none', '-o', 'readonly=on', name)
                    imported = True
                else:
                    export_tide()
                    result['active_export_ms'] = (time.monotonic_ns() - drain) / 1e6
                    # Wait for the owner to finish emitting diagnostics before snapshotting.
                    if args.phases:
                        log.flush()
                        with (root / 'mount.log').open('rb') as markers:
                            markers.seek(start)
                            phases = [line for line in markers.readlines() if line.startswith(b'QA_DIRECT ')]
                        with (root / 'worker.log').open('rb') as markers:
                            phases.extend(line for line in markers if line.startswith(b'QA_DIRECT '))
                        with args.phases.open('xb') as out:
                            out.writelines(phases)
                    owner = mount(readonly=True)
                assert 'ro' in command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').split(',')
                for path, data in rows:
                    assert path.read_bytes() == data, path
                result['verified_bytes'] = MIB * len(rows)
                result['data_sha256'] = hashlib.sha256(b''.join(data for _, data in rows)).hexdigest()
                if args.mode != 'zfs':
                    export_tide()
                    with member.open('rb') as image:
                        visible = image.read(32 * MIB)
                    witnesses = 0
                    at = -1
                    while (at := visible.find(b'VFSCMAN2', at + 1)) != -1:
                        witnesses += visible[at + 40:at + 44] == b'NIT2'
                    assert witnesses == (ROWS if use_units else 0), witnesses
                    result['witnesses'] = witnesses
            except BaseException:
                print((root / 'mount.log').read_text(), flush=True)
                raise
            finally:
                if imported:
                    export_zfs()
                stop(owner)
                stop(provider)
                if os.path.ismount(point):
                    command('umount', '--no-canonicalize', point)
        if args.trace:
            trace = args.trace.read_text()
            result['worker_frames'] = sealed_frames(trace)
            result['worker_copy_pipes'] = len(re.findall(
                r'(?m)^\d+\s+(?:pipe2\(\[[^\n]+\], O_CLOEXEC\)|<\.\.\. pipe2 resumed>\[[^\n]+\], O_CLOEXEC\))\s+= 0$', trace))
            magics = {'strict': rb'TFR1', 'unit': rb'TUR1', 'manifest': rb'TMR1'}
            result['worker_requests'] = {
                label: trace.count('iov_base="' + ''.join(f'\\x{byte:02x}' for byte in magic))
                for label, magic in magics.items()
            }
            expected = 'unit' if use_units else 'strict' if args.mode == 'hosted' else None
            assert all(n == 0 for key, n in result['worker_requests'].items() if key != expected), result
            assert result['worker_frames'] == sum(result['worker_requests'].values()), result
            # Diagnostic cases preserve partial counts for refusal attribution.
            if args.published_views:
                # Record shortfalls rather than stopping the paired bracket.
                result['published_route_exact'] = (result['worker_frames'] == ROWS
                                                   and result['first_read']['exact_reads'] == ROWS)
            elif expected and not args.phases:
                if expected == 'unit' and args.preopen:
                    # Preopening all files exceeds two idle-open inode views.
                    assert result['worker_frames'] == (ROWS if args.request_views else 2), result
                    assert result['first_read']['exact_reads'] == ROWS, result
                elif args.clients == 1:
                    assert result['worker_frames'] == ROWS, result
                else:
                    assert 0 < result['worker_frames'] <= ROWS, result
        print(json.dumps(result), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'provider', 'scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('mode', choices=('native', 'native-large', 'hosted', 'hosted-unit', 'zfs'))
    parser.add_argument('clients', type=int, choices=(1, 2, 4))
    parser.add_argument('--reuse-worker-pipe', action='store_true', help='keep an empty copy pipe per read worker')
    parser.add_argument('--custody', action='store_true', help='use the hosted read custody pipe')
    parser.add_argument('--preopen', action='store_true', help='exclude all opens and closes from timed reads')
    parser.add_argument('--request-views', action='store_true')
    parser.add_argument('--published-views', action='store_true')
    parser.add_argument('--mapped', action='store_true', help='map the sealed first-unit worker output')
    parser.add_argument('--hold-owner', action='store_true')
    parser.add_argument('--read-slots', type=int, choices=(1, 2, 4), default=1)
    parser.add_argument('--workers', type=int, choices=(1, 2, 4), default=2)
    parser.add_argument('--trace', type=lambda s: Path(s).resolve())
    parser.add_argument('--phases', type=lambda s: Path(s).resolve(),
                        help='collect private in-process markers, separately from benchmark runs')
    parser.add_argument('--owner-loop', action='store_true', help='record bounded diagnostic owner-loop spans')
    parser.add_argument('--unit-touch', action='store_true', help='touch mapped unit pages before hashing in diagnostics')
    parser.add_argument('--async-verify', action='store_true', help='use a separately supervised sealed-unit verifier')
    args = parser.parse_args()
    if (args.custody or args.reuse_worker_pipe) and args.mode != 'hosted-unit':
        parser.error('read pipe comparisons require hosted-unit')
    if args.async_verify and not (args.mapped and args.published_views and args.mode == 'hosted-unit'):
        parser.error('async verification requires the mapped published first-unit path')
    if args.unit_touch and not args.owner_loop:
        parser.error('unit-touch requires owner-loop diagnostics')
    if args.owner_loop and not (args.phases and args.mapped and args.mode == 'hosted-unit'):
        parser.error('owner-loop diagnostics require mapped hosted-unit phase collection')
    if args.mapped and not args.published_views:
        parser.error('the mapped output bracket requires published views')
    if args.published_views and not args.request_views:
        parser.error('published views require request views')
    if args.hold_owner and not (args.request_views and args.preopen and args.phases):
        parser.error('owner hold requires a preopened request-view diagnostic')
    if args.request_views and (args.mode != 'hosted-unit' or args.read_slots < 2):
        parser.error('request views require hosted-unit and at least two completion slots')
    if args.read_slots == 4 and not args.published_views:
        parser.error('four read slots require published views')
    if args.phases and args.mode == 'zfs':
        parser.error('internal phase markers require a diagnostic TideFS build')
    if args.preopen and args.mode not in ('native', 'hosted-unit', 'zfs'):
        parser.error('the preopen bracket uses native, hosted-unit, and OpenZFS')
    if args.trace and args.mode == 'zfs':
        parser.error('the trace counts TideFS read-worker completions')
    run(args)
