#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare sustained durable writes through local Linux ublk and OpenZFS."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import statistics
import subprocess as sp
import tempfile

HERE = Path(__file__).resolve().parent
PAGES = 16384
MEMBER_BYTES = 256 << 20
PARTITION_OFFSET = 1 << 20
IMAGE_BYTES = MEMBER_BYTES + 2 * PARTITION_OFFSET


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def stage(opts, power, dst):
    # Use one initrd, VM shape and QEMU cache policy for both real carriers.
    with tempfile.TemporaryDirectory(prefix='initrd-', dir=dst) as name:
        root = Path(name)
        for directory in ('bin', 'dev', 'proc', 'sys', 'etc', 'run', 'root'):
            (root / directory).mkdir()
        (root / 'bin/sh').symlink_to('busybox')
        (root / 'etc/mtab').symlink_to('/proc/self/mounts')
        files = {HERE / 'init': 'init', opts.cli: 'bin/tidefsctl', opts.busybox: 'bin/busybox',
                 opts.spl: 'spl.ko', opts.zfs: 'zfs.ko',
                 opts.zpool_tool: 'bin/zpool', opts.zfs_tool: 'bin/zfs'}
        if opts.ublk == 'builtin':
            print('input builtin ublk', flush=True)
        else:
            files[opts.ublk] = 'ublk.ko'
        if opts.member_trace:
            files[HERE / 'member-trace'] = 'member-trace'
        binaries = [opts.cli, opts.zpool_tool, opts.zfs_tool, opts.busybox]
        if opts.profile == 'mixed':
            (root / 'mnt').mkdir()
            files[HERE.parent / 'power-cut/mixed-mirror'] = 'mixed-mirror'
            files[HERE / 'mixed-zvol'] = 'mixed-zvol'
            files[opts.zvol_id] = 'bin/zvol_id'
            binaries.append(opts.zvol_id)
        if opts.mounted_write_trace:
            files[HERE / 'mounted-write-trace'] = 'mounted-write-trace'
            trace = runpy.run_path(str(HERE / 'mounted-write-trace.py'))
            (root / 'mounted-write-offsets').write_text(trace['probe_offsets'](
                opts.cli, opts.mounted_checkpoint_phases, opts.mounted_flush_phases, opts.mounted_prepare_phases))
            if opts.mounted_flush_phases or opts.mounted_prepare_phases:
                (root / 'mounted-flush-phases').touch()
            if opts.mounted_prepare_phases:
                (root / 'mounted-prepare-phases').touch()
            if opts.mounted_prepare_sync:
                (root / 'mounted-prepare-sync').touch()
        for binary in binaries:
            for path in power['elf_runtime_paths'](binary):
                target = path.relative_to('/')
                # /init mounts these filesystems before starting any carrier.
                if target.parts[0] in ('dev', 'proc', 'sys'):
                    raise RuntimeError(f'{binary}: runtime path {path} is hidden by a guest mount; '
                                       'supply a build installed outside /dev, /proc and /sys')
                files[path] = target
        for source, target in files.items():
            path = root / target
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, path)
            path.chmod(0o755)
            print('input', digest(path), str(source), str(target), flush=True)
        (root / 'test-key').write_text(os.urandom(32).hex())
        if opts.profile == 'mixed':
            source, consumer = HERE.parent / 'power-cut/mixed-consumer.c', root / 'bin/m2-consumer'
            flags = ['-pthread']
        else:
            source, consumer = HERE / 'consumer.c', root / 'bin/consumer'
            flags = ['-DMEASURE_PHASES'] if opts.phase_breakdown else []
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                *flags, source, '-o', consumer], check=True, timeout=30)
        print('consumer', digest(consumer), flush=True)
        names = ['./' + str(path.relative_to(root)) for path in sorted(root.rglob('*'))]
        with (dst / 'boot.cpio').open('xb') as archive:
            sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=root,
                   input=('\0'.join(names) + '\0').encode(), stdout=archive, check=True, timeout=45)
        sp.run(['gzip', '-1', dst / 'boot.cpio'], check=True, timeout=45)


def file_offer_result(rows, period_us, syscall_p95_ms):
    marker = 'M2:mixed-file-offers '
    matches = [row[len(marker):] for row in rows if row.startswith(marker)]
    if not period_us:
        if matches:
            raise RuntimeError('unexpected paced file samples')
        return {}
    if len(matches) != 1:
        raise RuntimeError('missing or duplicate paced file samples')
    count, period, p95, dispatch, missed = map(int, matches[0].split())
    if not (count == 1536 and period == period_us * 1000 and 0 <= dispatch <= p95
            and p95 / 1e6 >= syscall_p95_ms and 0 <= missed <= count
            and (p95 > period) == (missed > count - (count * 95 + 99) // 100)):
        raise RuntimeError(f'invalid paced file samples: {matches[0]}')
    return dict(file_period_us=period_us, file_offer_p95_ms=p95 / 1e6,
                file_dispatch_p95_ms=dispatch / 1e6, file_deadline_misses=missed)


def measure(opts, power, dst, arm, run):
    out = dst / f'{run}-{arm}'
    out.mkdir()
    media = [out / f'member-{n}.raw' for n in ('a', 'b')]
    for path in media:
        with path.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, IMAGE_BYTES)
        # Both stacks get identical, pre-existing GPT partitions. This also
        # avoids OpenZFS whole-disk labeling in a guest without udev.
        spec = f'label: gpt\nunit: sectors\n\nstart=2048, size={MEMBER_BYTES // 512}\n'
        sp.run(['sfdisk', '--quiet', path], text=True, input=spec, check=True, timeout=30)

    trace = runpy.run_path(str(HERE / 'mounted-write-trace.py')) if opts.mounted_write_trace else None
    capture = out / 'mounted-write.trace.gz'

    def boot(action, seconds, **requirements):
        mode = f'{arm}-{action}'
        cmdline = f'bench_profile={opts.profile}'
        if opts.mixed_file_period_us and action == 'write':
            cmdline += f' bench_file_period_us={opts.mixed_file_period_us}'
        if opts.member_trace and action == 'write':
            cmdline += ' bench_member_trace=1'
        argv = power['guest_command'](opts.kernel, dst / 'boot.cpio.gz', mode, media[0], media[1:],
                                      kvm=True, extra_cmdline=cmdline)
        if trace and action == 'write':
            argv += trace['trace_device'](str(capture))
        return power['run_guest'](argv, out, mode, seconds, **requirements)

    if opts.profile == 'mixed':
        markers = ('M2:mixed-write-probes-armed', 'M2:mixed-write-trace-sent') if trace else ()
        writes = boot('write', 1500, expect=markers)
        cold = boot('reopen', 240, expect=('M2:mixed-sustained-cold-exact',))
        result = dict(arm=arm, trial=run, **power['report_mixed_sync'](writes, cold))
        result.update(file_offer_result(writes, opts.mixed_file_period_us, result['file_p95_ms']))
        if opts.mounted_flush_phases or opts.mounted_prepare_phases:
            result.update(trace['read_flush_trace'](capture, writes, opts.mounted_prepare_phases,
                                                    opts.mounted_prepare_sync))
        elif trace:
            result.update(trace['read_trace'](capture, writes, result, opts.mounted_checkpoint_phases))
    else:
        result = measure_volume(opts, power, boot, media, arm, run)
    print(json.dumps(result), flush=True)
    for path in media:
        path.unlink()
    return result


def measure_volume(opts, power, boot, media, arm, run):
    marker = 'M2:mirror-durable-writes '
    boot('seed', 240, expect=(f'M2:mirror-seed-check-exact pages={PAGES}',))
    phase_marker = 'M2:mirror-write-phases '
    phase_requirement = ({'expect': (phase_marker,)} if opts.phase_breakdown
                         else {'forbid': (phase_marker,)})
    if opts.member_trace:
        phase_requirement['expect'] = ('M2:member-trace-begin ', 'M2:member-trace-end')
    rows = boot('write', 1500 if opts.profile == 'sustained' else 150,
                cut_when=(marker,), **phase_requirement)
    if arm == 'ublk' and opts.profile == 'sustained':
        spans = [power['selected_span'](path, offset=PARTITION_OFFSET, member_bytes=MEMBER_BYTES)
                 for path in media]
        generation = spans[0][0]
        if generation <= 2 or generation != spans[1][0]:
            raise RuntimeError(f'expected matching advanced mirror span generations: {spans}')
        print('TideFS span generation after cut:', generation,
              'inventory bytes per member:', [size for _, _, size in spans], flush=True)
    boot('reopen', 240, expect=(f'M2:mirror-check-exact pages={PAGES}',))
    (row,) = [row for row in rows if row.startswith(marker)]
    count, elapsed, p95 = (int(value) for value in row[len(marker):].split())
    if count != (12288 if opts.profile == 'sustained' else 64) or not 0 < p95 <= elapsed:
        raise RuntimeError(f'invalid completed timing: {row}')
    result = dict(arm=arm, trial=run, exact_pages=PAGES, writes=count,
                  writes_per_s=count * 1e9 / elapsed, p95_ms=p95 / 1e6)
    if opts.phase_breakdown:
        (phase,) = [row for row in rows if row.startswith(phase_marker)]
        n, write, sync, write_p95, sync_p95 = map(int, phase[len(phase_marker):].split())
        if n != count or not (0 < write_p95 <= write and 0 < sync_p95 <= sync
                              and write + sync <= elapsed):
            raise RuntimeError(f'invalid completed phases: {phase}')
        result.update(write_total_ms=write / 1e6, sync_total_ms=sync / 1e6,
                      write_p95_ms=write_p95 / 1e6, sync_p95_ms=sync_p95 / 1e6,
                      other_total_ms=(elapsed - write - sync) / 1e6)
    if opts.member_trace:
        read_trace = runpy.run_path(str(HERE / 'member-trace.py'))['read_trace']
        result.update(read_trace(rows, count))
    return result


def summarize(samples, mixed=False):
    medians, deviations = {}, {}
    metrics = (('file_writes_per_s', 'file_p95_ms', 'volume_writes_per_s', 'volume_p95_ms',
                'export_writes_per_s', 'drain_ms', 'import_ms') if mixed else ('writes_per_s', 'p95_ms'))
    for arm, runs in samples.items():
        medians[arm] = {key: statistics.median(row[key] for row in runs) for key in metrics}
        deviations[arm] = {key: max(abs(row[key] / medians[arm][key] - 1) for row in runs) for key in metrics}
        print(json.dumps(dict(arm=arm, median=medians[arm], max_relative_deviation=deviations[arm])))
    ratios = {key: medians['ublk'][key] / medians['zvol'][key] for key in metrics}
    noise = {key: max(per_arm[key] for per_arm in deviations.values()) for key in metrics}
    stable = all(value <= .05 for value in noise.values())
    meets = stable and all(ratios[key] >= 1 - noise[key] if key.endswith('writes_per_s')
                           else ratios[key] <= 1 + noise[key] for key in metrics)
    print(json.dumps(dict(tidefs_over_zvol=ratios, stable=stable, matched_durable_write_target=meets)))
    return 0 if meets else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('revision')
    parser.add_argument('cli_sha256')
    for name in ('cli', 'kernel', 'busybox'):
        parser.add_argument(name, type=lambda s: Path(s).resolve())
    parser.add_argument('ublk', type=lambda s: s if s == 'builtin' else Path(s).resolve(),
                        help="matching ublk module, or 'builtin' when BLK_DEV_UBLK=y")
    for name in ('zfs', 'spl', 'zfs_tool', 'zpool_tool', 'artifacts'):
        parser.add_argument(name, type=lambda s: Path(s).resolve())
    parser.add_argument('--profile', choices=('sustained', 'smoke', 'mixed'), default='sustained')
    parser.add_argument('--zvol-id', type=lambda s: Path(s).resolve(),
                        help='matching OpenZFS zvol_id helper for --profile mixed')
    parser.add_argument('--mixed-file-period-us', type=int,
                        help='pace file offers in the mixed comparison; diagnostic only')
    parser.add_argument('--phase-breakdown', action='store_true',
                        help='time each syscall for diagnosis, not performance acceptance')
    parser.add_argument('--member-trace', action='store_true',
                        help='correlate member I/O with sync calls in the smoke guest')
    parser.add_argument('--mounted-write-trace', action='store_true',
                        help='trace one exact TideFS mixed run, not timed acceptance')
    parser.add_argument('--mounted-prepare-sync', action='store_true',
                        help='measure sync syscalls inside the joined member barrier routines')
    phases = parser.add_mutually_exclusive_group()
    phases.add_argument('--mounted-flush-phases', action='store_true',
                        help='attribute volume fsync on the installed 6c4eb1c3d build')
    phases.add_argument('--mounted-prepare-phases', action='store_true',
                        help='attribute both member seals on the installed 6c4eb1c3d build')
    phases.add_argument('--mounted-checkpoint-phases', action='store_true',
                        help='attribute checkpoint subphases on the recorded 29a174f2f build')
    opts = parser.parse_args()
    if opts.mixed_file_period_us is not None and (
            opts.profile != 'mixed' or not 1 <= opts.mixed_file_period_us <= 100000
            or opts.mounted_write_trace):
        parser.error('--mixed-file-period-us needs untraced --profile mixed and 1–100000 µs')
    if opts.mounted_prepare_sync and not opts.mounted_prepare_phases:
        parser.error('--mounted-prepare-sync requires --mounted-prepare-phases')
    if opts.mounted_checkpoint_phases:
        trace = runpy.run_path(str(HERE / 'mounted-write-trace.py'))
        if not opts.mounted_write_trace or opts.cli_sha256 != trace['PHASE_CLI']:
            parser.error('--mounted-checkpoint-phases requires --mounted-write-trace and its recorded CLI')
    if opts.mounted_flush_phases or opts.mounted_prepare_phases:
        trace = runpy.run_path(str(HERE / 'mounted-write-trace.py'))
        if not opts.mounted_write_trace or (opts.revision, opts.cli_sha256) != trace['FLUSH_INSTALL']:
            parser.error('mounted flush and prepare phases require --mounted-write-trace and the recorded install')
    if opts.mounted_write_trace and opts.profile != 'mixed':
        parser.error('--mounted-write-trace needs --profile mixed')
    if (opts.profile == 'mixed') != bool(opts.zvol_id) or (opts.profile == 'mixed' and opts.phase_breakdown):
        parser.error('use --profile mixed with --zvol-id and without --phase-breakdown')
    if opts.member_trace and (opts.profile != 'smoke' or opts.phase_breakdown):
        parser.error('--member-trace needs --profile smoke without --phase-breakdown')
    if not re.fullmatch('[0-9a-f]{40}', opts.revision) or digest(opts.cli) != opts.cli_sha256:
        parser.error('pass the exact revision and SHA-256 of the installed CLI')
    if ',' in str(opts.artifacts) or not os.access('/dev/kvm', os.R_OK | os.W_OK):
        parser.error('need access to KVM and an artifact path without commas')
    if shutil.disk_usage(opts.artifacts.parent).free < 3 * IMAGE_BYTES:
        parser.error('need at least 774 MiB free in the private scratch directory')
    opts.artifacts.mkdir(mode=0o700)
    print('revision', opts.revision, 'CLI', opts.cli_sha256, 'kernel', digest(opts.kernel),
          'profile', opts.profile, 'phase_breakdown', opts.phase_breakdown, flush=True)
    power = runpy.run_path(str(HERE.parent / 'power-cut/run.py'))
    stage(opts, power, opts.artifacts)
    if opts.mounted_write_trace:
        measure(opts, power, opts.artifacts, 'ublk', 1)
        print('MIXED-MOUNTED-WRITE-TRACE-EXACT (not timed acceptance)')
        return 0
    orders = [('zvol', 'ublk'), ('ublk', 'zvol'), ('zvol', 'ublk')]
    samples = {'ublk': [], 'zvol': []}
    for run, arms in enumerate(orders[:1] if opts.profile == 'smoke' else orders, 1):
        for arm in arms:
            samples[arm].append(measure(opts, power, opts.artifacts, arm, run))
    if opts.mixed_file_period_us:
        print('MIRRORED-PACED-FILE-EXACT (not timed acceptance)')
        return 0
    if opts.phase_breakdown:
        print('MIRRORED-WRITE-PHASES-EXACT (not timed acceptance)')
        return 0
    if opts.member_trace:
        print('MIRRORED-MEMBER-TRACE-EXACT (smoke only, not timed acceptance)')
        return 0
    if opts.profile == 'smoke':
        print('MIRRORED-CUT-SMOKE-EXACT (not timed acceptance)')
        return 0
    return summarize(samples, mixed=opts.profile == 'mixed')


if __name__ == '__main__':
    raise SystemExit(main())
