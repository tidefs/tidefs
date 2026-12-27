#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify both directions of same-member ublk and native block handoff in disposable Linux."""
import argparse
from collections import Counter
import hashlib
import os
import re
from pathlib import Path
import runpy
import selectors
import signal
import statistics
import struct
import shutil
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from raw_inventory_probe import span_tip

RAW_CHOICE_BYTES = 216
RANGE_TIMINGS = r'^M3B:ordinary-range-cost pages=(1|32) reads=2048 elapsed_ns=([1-9]\d*) p95_ns=([1-9]\d*)$'


HERE = Path(__file__).resolve().parent


def stage(opts, dst):
    runtime = runpy.run_path(str(HERE.parent / 'power-cut' / 'run.py'))['elf_runtime_paths']
    ext4 = opts.profile and any(x in opts.profile for x in EXT4_CUTS)
    with tempfile.TemporaryDirectory(prefix='initrd-', dir=dst) as tmp:
        out = Path(tmp)
        for name in ('bin', 'dev', 'proc', 'sys', 'work', 'etc', 'mnt'):
            (out / name).mkdir()
        files = [(opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'),
                 (opts.module, 'block.ko'), (HERE / 'init', 'init')]
        if opts.ublk is not None:
            files.append((opts.ublk, 'ublk.ko'))
        if opts.compare_zvol or opts.compare_ordinary_zvol or opts.compare_ordinary_read_zvol:
            files.extend(((opts.spl, 'spl.ko'), (opts.zfs, 'zfs.ko')))
            (out / 'etc/mtab').symlink_to('/proc/self/mounts')
            for name in ('zpool', 'zfs'):
                exe = opts.zfs_userspace / 'sbin' / name
                files.append((exe, f'bin/{name}'))
                paths = system_runtime(exe, opts.zfs_userspace)
                for src in paths:
                    dest = str(src.relative_to(opts.zfs_userspace)) if src.is_relative_to(opts.zfs_userspace) else str(src.relative_to('/'))
                    (out / dest).parent.mkdir(parents=True, exist_ok=True)
                    files.append((src, dest))
        if opts.dmsetup:
            files.append((opts.dmsetup, 'bin/dmsetup'))
            if opts.dm_flakey != 'builtin':
                files.append((opts.dm_flakey, 'dm-flakey.ko'))
            for src in system_runtime(opts.dmsetup, Path('/')):
                dest = src.relative_to('/')
                (out / dest).parent.mkdir(parents=True, exist_ok=True)
                files.append((src, dest))
        if ext4:
            (out / 'etc/mtab').symlink_to('/proc/self/mounts')
            for exe in opts.ext4_tools:
                files.append((exe, f'bin/{exe.name}'))
                for src in system_runtime(exe, Path('/')):
                    dest = src.relative_to('/')
                    (out / dest).parent.mkdir(parents=True, exist_ok=True)
                    files.append((src, dest))
        for candidate, name in files:
            shutil.copyfile(candidate, out / name)
            (out / name).chmod(0o755)
        (out / 'bin/sh').symlink_to('busybox')
        consumers = ('consumer', 'indexed', 'denywrite', 'damage', 'indexed-cost')
        if ext4:
            consumers += ('ext4-files',)
        for name in consumers:
            source = HERE / (name + '.c') if name != 'consumer' else HERE.parent / 'power-cut' / 'consumer.c'
            sp.run(['cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-static',
                    source, '-o', out / 'bin' / name], check=True)
        if opts.height_recut:
            sp.run(['cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-fPIC', '-shared',
                    HERE / 'height-recut.c', '-ldl', '-o', out / 'height-recut.so'], check=True)
        for source in runtime(opts.cli):
            lib = out / source.relative_to('/')
            lib.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, lib)
            lib.chmod(0o755)
        with (dst / 'boot.cpio').open('xb') as archive:
            names = ['./' + str(p.relative_to(out)) for p in sorted(out.rglob('*'))]
            sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=out,
                   input=('\0'.join(names) + '\0').encode(), stdout=archive, check=True)
        sp.run(['gzip', '-1', dst / 'boot.cpio'], check=True)


def system_runtime(exe, root):
    # Use distro tools and their matched package libraries, not the Nix CLI's loader.
    env = {key: value for key, value in os.environ.items() if not key.startswith('LD_')}
    env['LC_ALL'] = 'C'
    loader = Path('/lib64/ld-linux-x86-64.so.2')
    paths = {loader}
    listing = sp.check_output([loader, '--library-path', root / 'lib/x86_64-linux-gnu',
                               '--list', exe], text=True, env=env)
    for line in listing.splitlines():
        value = line.rsplit('=>', 1)[-1].strip().rsplit(' (', 1)[0]
        if value.startswith('/'):
            paths.add(Path(value))
    return sorted(paths)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'kernel', 'busybox', 'module'):
        p.add_argument(name, type=lambda s: Path(s).resolve())
    p.add_argument('ublk', type=lambda s: None if s == 'builtin' else Path(s).resolve(),
                   help="matching ublk module file, or 'builtin' for a kernel with BLK_DEV_UBLK=y")
    p.add_argument('artifacts', type=lambda s: Path(s).resolve())
    p.add_argument('--accel', choices=('kvm', 'tcg'), default='tcg')
    mode = p.add_mutually_exclusive_group()
    mode.add_argument('--compare-zvol', action='store_true', help='alternate native and OpenZFS VM cuts')
    mode.add_argument('--compare-ordinary-read-zvol', action='store_true',
                      help='alternate verified warm ordinary native and raw zvol reads')
    mode.add_argument('--compare-ordinary-zvol', action='store_true', help='alternate sustained ordinary native and raw zvol VM cuts')
    p.add_argument('--ordinary-handoff-checkpoint', action='store_true',
                   help='checkpoint before every mixed handoff or fault that explicit checkpoint')
    p.add_argument('--ordinary-wide-catalog', action='store_true',
                   help='run ordinary-native-mixed-cut on a 128 MiB member with 32 extra sibling filesystems')
    p.add_argument('--ordinary-range-stock', action='store_true',
                   help='require the 4 KiB stock ceiling and time it without a cross-request fault test')
    p.add_argument('--ordinary-attribution', action='store_true', help='profile ordinary raw-member writes and lower I/O')
    p.add_argument('--replayable', action='store_true',
                   help='use a replayable member in the native arm (requires --compare-zvol)')
    p.add_argument('--checkpoint-after-ack', action='store_true',
                   help='measure a clean checkpoint instead of cutting QEMU (requires --compare-zvol)')
    p.add_argument('--aio-dsync', action='store_true',
                   help='submit one O_DIRECT|O_DSYNC native AIO write at a time')
    p.add_argument('--spl', type=lambda s: Path(s).resolve())
    p.add_argument('--zfs', type=lambda s: Path(s).resolve())
    p.add_argument('--zfs-userspace', type=lambda s: Path(s).resolve(), help='extracted distro packages with sbin tools and libraries')
    mode.add_argument('--measure-indexed', action='store_true', help='alternate three runs per indexed population')
    mode.add_argument('--profile', action='append', choices=('flat', 'indexed', 'native-rw', 'native-cut', 'native-indexed-cut', 'native-indexed-corrupt', 'native-flush-trace', 'native-replay-trace', 'native-flush-error', 'native-checkpoint-error-cut', 'native-ext4-cut', 'native-flat-promotion-cut', 'native-zero-cut', 'native-height-refusal', 'native-height-cut', 'native-height-mixed-cut', 'ordinary-native-split', 'ordinary-ublk-scatter', 'ordinary-native-read', 'ordinary-native-range', 'ordinary-native-range-io-error', 'ordinary-native-serial-over-budget', 'ordinary-native-repeat-readonly-handoff', 'ordinary-native-refusal', 'ordinary-native-write', 'ordinary-native-write-cut', 'ordinary-native-write-prefix', 'ordinary-native-write-error', 'ordinary-native-reservation-error', 'ordinary-native-write-repeat-cut', 'ordinary-native-space-cut', 'ordinary-native-rollover-cut', 'ordinary-native-reuse-cut', 'ordinary-native-retained-cut', 'ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut', 'ordinary-native-rollover-fault', 'ordinary-native-retained-fault', 'ordinary-native-mixed-fault', 'ordinary-ext4-cut', 'ordinary-ublk-ext4-reuse-cut', *PENDING_HEIGHT_CUTS))
    p.add_argument('--expect-ordinary-native-write-refusal', action='store_true',
                   help='require the old read-only native block behavior and unchanged predecessor')
    p.add_argument('--ext4-tools', type=Path, help='directory containing mkfs.ext4 and e2fsck')
    p.add_argument('--ordinary-ext4-mirror', action='store_true', help='use two mirrored raw members for the ordinary ublk ext4 reuse test')
    p.add_argument('--ordinary-ext4-mounted', choices=('strict', 'writeback'),
                   help='attach ext4 to the live FUSE owner and retain an independent FUSE guard')
    p.add_argument('--without-index-seeding', action='store_true',
                   help='do not write outside the inner ext4 filesystem to force a radix index')
    p.add_argument('--expect-native-zero-refusal', action='store_true',
                   help='require refusal of an aligned zero write on the pre-fix module')
    p.add_argument('--expect-native-flat-refusal', action='store_true',
                   help='require refusal of a pre-fix flat replayable native handoff')
    p.add_argument('--expect-native-shape-refusal', action='store_true',
                   help='reproduce the native ext4 fsync refusal instead of accepting the gate')
    p.add_argument('--dmsetup', type=lambda s: Path(s).resolve())
    p.add_argument('--dm-flakey', type=lambda s: s if s == 'builtin' else Path(s).resolve(),
                   help="matching dm-flakey module file, or 'builtin' for CONFIG_DM_FLAKEY=y")
    p.add_argument('--height-recut', choices=('before', 'after'),
                   help='cut the cold height replay before its first selector store or after its barrier')
    opts = p.parse_args()
    if opts.height_recut and (not opts.profile or set(opts.profile) - set(PENDING_HEIGHT_CUTS)):
        p.error('--height-recut requires only native-height[-mixed]-pending-cut profiles')
    if (opts.compare_zvol or opts.compare_ordinary_zvol or opts.compare_ordinary_read_zvol) and (opts.accel != 'kvm' or not all((opts.spl, opts.zfs, opts.zfs_userspace))):
        p.error('zvol comparisons need KVM, --spl, --zfs and --zfs-userspace')
    if opts.ordinary_wide_catalog and opts.profile != ['ordinary-native-mixed-cut']:
        p.error('--ordinary-wide-catalog requires only ordinary-native-mixed-cut')
    if opts.ordinary_handoff_checkpoint and (not opts.profile or set(opts.profile) - {
            'ordinary-native-mixed-changed-cut', 'ordinary-native-mixed-fault'}):
        p.error('--ordinary-handoff-checkpoint requires mixed changed-cut or mixed-fault profiles')
    if opts.ordinary_range_stock and opts.profile != ['ordinary-native-range']:
        p.error('--ordinary-range-stock requires only --profile ordinary-native-range')
    if opts.ordinary_attribution and opts.profile != ['ordinary-native-reuse-cut']:
        p.error('--ordinary-attribution requires --profile ordinary-native-reuse-cut')
    if opts.replayable and not opts.compare_zvol:
        p.error('--replayable requires --compare-zvol')
    if opts.checkpoint_after_ack and not opts.compare_zvol:
        p.error('--checkpoint-after-ack requires --compare-zvol')
    if opts.aio_dsync and not (opts.compare_zvol or opts.profile == ['native-replay-trace']):
        p.error('--aio-dsync needs --compare-zvol or --profile native-replay-trace')
    fault = bool({'native-flush-error', 'native-checkpoint-error-cut'}.intersection(opts.profile or ()))
    if fault != bool(opts.dmsetup) or fault != bool(opts.dm_flakey):
        p.error('supply --dmsetup and --dm-flakey exactly when testing a native I/O fault profile')
    if opts.expect_ordinary_native_write_refusal and opts.profile != ['ordinary-native-write']:
        p.error('--expect-ordinary-native-write-refusal requires only --profile ordinary-native-write')
    classic_ext4 = 'native-ext4-cut' in (opts.profile or ())
    ext4 = bool(set(EXT4_CUTS).intersection(opts.profile or ()))
    if opts.expect_native_zero_refusal and 'native-zero-cut' not in (opts.profile or ()):
        p.error('--expect-native-zero-refusal requires --profile native-zero-cut')
    if opts.without_index_seeding and not classic_ext4:
        p.error('--without-index-seeding requires --profile native-ext4-cut')
    if opts.expect_native_flat_refusal and not opts.without_index_seeding:
        p.error('--expect-native-flat-refusal requires --without-index-seeding')
    if opts.expect_native_shape_refusal and opts.without_index_seeding:
        p.error('--expect-native-shape-refusal requires an indexed fixture')
    if opts.expect_native_shape_refusal and not classic_ext4:
        p.error('--expect-native-shape-refusal requires --profile native-ext4-cut')
    if opts.ordinary_ext4_mirror and opts.profile != ['ordinary-ublk-ext4-reuse-cut']:
        p.error('--ordinary-ext4-mirror requires only --profile ordinary-ublk-ext4-reuse-cut')
    if opts.ordinary_ext4_mounted and (opts.ordinary_ext4_mirror or
                                       opts.profile != ['ordinary-ublk-ext4-reuse-cut']):
        p.error('--ordinary-ext4-mounted requires only --profile ordinary-ublk-ext4-reuse-cut and one member')
    if ext4 != bool(opts.ext4_tools):
        p.error('supply --ext4-tools exactly when testing an ext4 cut')
    if ext4:
        opts.ext4_tools = tuple(opts.ext4_tools.resolve() / name for name in ('mkfs.ext4', 'e2fsck'))
        if any(not exe.is_file() or not os.access(exe, os.X_OK) for exe in opts.ext4_tools):
            p.error('--ext4-tools must contain executable mkfs.ext4 and e2fsck')
    dst = opts.artifacts
    if ',' in str(dst):
        p.error('QEMU disk path cannot contain a comma')
    os.umask(0o077)
    dst.mkdir(mode=0o700)
    stage(opts, dst)
    opts.boot_image = dst / 'boot.cpio.gz'
    if opts.compare_ordinary_read_zvol:
        compare_ordinary_read_zvol(opts, dst)
        return
    if opts.compare_ordinary_zvol:
        compare_ordinary_zvol(opts, dst)
        return
    if opts.compare_zvol:
        compare_zvol(opts, dst)
        return
    if opts.measure_indexed:
        measure_indexed(opts, dst)
        return
    for profile in opts.profile or ('flat', 'indexed', 'native-rw', 'native-cut'):
        exercise(opts, dst, profile)


def checkpoint_sample(lines, split, source):
    elapsed = [int(m[1]) for line in lines
               if (m := re.fullmatch(r'M3B:checkpoint elapsed_ns=([1-9]\d*)', line))]
    parts = [tuple(map(int, m.groups())) for line in lines
             if (m := re.fullmatch(r'M3B:checkpoint-parts command_ns=([1-9]\d*) '
                                    r'backing_sync_ns=([1-9]\d*)', line))]
    if len(elapsed) != 1 or len(parts) != int(split) or (split and sum(parts[0]) != elapsed[0]):
        raise SystemExit(f'incomplete or inconsistent checkpoint timings; see {source}')
    return elapsed[0], parts[0] if split else None


def compare_zvol(opts, dst):
    data = {'native': [], 'zvol': []}
    checkpoints = {'native': [], 'zvol': []}
    parts = {'native': [], 'zvol': []}
    for trial in range(1, 4):
        for arm in ('native', 'zvol'):
            out = dst / f'{trial}-{arm}'
            out.mkdir()
            phase = 'checkpoint' if opts.checkpoint_after_ack else 'cut'
            profile = f'compare-{arm}-{phase}'
            exercise(opts, out, profile)
            log = (out / f'{profile}.console').read_text()
            match = re.findall(r'^M3B:write-cost seeds=240 operations=48 elapsed_ns=(\d+) p95_ns=(\d+)$',
                               log, re.M)
            if len(match) != 1:
                raise SystemExit(f'bad measurement in {out}')
            ns, p95 = map(int, match[0])
            data[arm].append((48 * 4096 * 1e9 / (ns * 2**20), p95 / 1e6))
            if opts.checkpoint_after_ack:
                elapsed, split = checkpoint_sample(log.splitlines(), arm == 'zvol' or opts.replayable, out)
                checkpoints[arm].append(elapsed / 1e6)
                if split is not None:
                    parts[arm].append(tuple(t / 1e6 for t in split))
    for arm, trials in data.items():
        throughput, tail = map(statistics.median, zip(*trials))
        print(f'{arm}: median {throughput:.4f} MiB/s, p95 {tail:.3f} ms, trials {trials}')
        rates, tails = zip(*trials)
        print(f'{arm}: throughput spread {(max(rates) - min(rates)) / throughput:.2%}, '
              f'p95 spread {(max(tails) - min(tails)) / tail:.2%}')
        if opts.checkpoint_after_ack:
            samples = checkpoints[arm]
            print(f'{arm}: median checkpoint {statistics.median(samples):.3f} ms, trials {samples}')
            if parts[arm]:
                for name, spans in zip(('command', 'backing sync'), zip(*parts[arm])):
                    print(f'{arm}: median checkpoint {name} {statistics.median(spans):.3f} ms, trials {list(spans)}')



def compare_ordinary_read_zvol(opts, dst):
    samples = {}
    for trial in range(1, 4):
        arms = ('native', 'zvol') if trial % 2 else ('zvol', 'native')
        for arm in arms:
            out = dst / f'{trial}-{arm}'
            out.mkdir()
            disk = out / 'member.raw'
            with disk.open('xb') as raw:
                raw.truncate((130 if arm == 'zvol' else 128) * 1024**2)
            if arm == 'zvol':
                sp.run(['sfdisk', '--quiet', '--no-reread', '--no-tell-kernel', disk], check=True,
                       text=True, input='label: gpt\nunit: sectors\n\nstart=2048, size=262144\n')
            prefix = 'ordinary-native-range' if arm == 'native' else 'ordinary-zvol-range'
            boot(opts, out, disk, prefix + '-seed')
            with disk.open('rb') as raw:
                before = hashlib.file_digest(raw, 'sha256').digest()
            boot(opts, out, disk, prefix + '-cost')
            with disk.open('rb') as raw:
                if hashlib.file_digest(raw, 'sha256').digest() != before:
                    raise SystemExit(f'read-only timing changed the member: {out}')
            log = (out / f'{prefix}-cost.console').read_text()
            for pages, elapsed, p95 in re.findall(RANGE_TIMINGS, log, re.M):
                samples.setdefault((arm, int(pages)), []).append((2048 * 1e9 / int(elapsed), int(p95) / 1e6))
            disk.unlink()
    for pages in (1, 32):
        for arm in ('native', 'zvol'):
            values = samples[(arm, pages)]
            print(f'{arm} {pages * 4} KiB: trials {values}')
            for unit, rows in zip(('IOPS', 'p95 ms'), zip(*values)):
                median = statistics.median(rows)
                print(f'{arm} {pages * 4} KiB: median {median:.4f} {unit}, '
                      f'spread {(max(rows) - min(rows)) / median:.2%}')



def compare_ordinary_zvol(opts, dst):
    samples = {'native': [], 'zvol': []}
    for trial in range(1, 4):
        for arm, profile in (('native', 'ordinary-native-reuse-cut'), ('zvol', 'steady-zvol-cut')):
            out = dst / f'{trial}-{arm}'
            out.mkdir()
            exercise(opts, out, profile)
            log = (out / f'{profile}.console').read_text()
            times = re.findall(r'^M3B:ordinary-timing operations=12288 elapsed_ns=([1-9]\d*) p95_ns=([1-9]\d*)$',
                               log, re.M)
            if len(times) != 1:
                raise SystemExit(f'missing ordinary write timings; see {out}')
            elapsed, p95 = map(int, times[0])
            print(f'{trial}-{arm}: elapsed={elapsed} ns, p95={p95} ns')
            samples[arm].append((12288 * 4096 * 1e9 / (elapsed * 2**20), p95 / 1e6))
    for arm, trials in samples.items():
        rate, p95 = map(statistics.median, zip(*trials))
        rates, tails = zip(*trials)
        print(f'{arm}: median {rate:.4f} MiB/s, p95 {p95:.3f} ms, trials {trials}')
        print(f'{arm}: throughput spread {(max(rates) - min(rates)) / rate:.2%}, '
              f'p95 spread {(max(tails) - min(tails)) / p95:.2%}')


def measure_indexed(opts, dst):
    data = {'small': [], 'large': []}
    for trial in range(1, 4):
        # Alternate populations, starting each measurement from fresh media.
        for size in ('small', 'large'):
            out = dst / f'{trial}-{size}'
            out.mkdir()
            profile = f'cost-{size}-cut'
            exercise(opts, out, profile)
            log = (out / f'{profile}.console').read_text()
            m = re.findall(r'^M3B:write-cost seeds=(\d+) operations=48 elapsed_ns=(\d+) p95_ns=(\d+)$',
                           log, re.M)
            seeds = 80 if size == 'small' else 240
            if len(m) != 1 or int(m[0][0]) != seeds:
                raise SystemExit(f'bad measurement in {out}')
            _, ns, p95 = map(int, m[0])
            data[size].append((48 * 4096 * 1e9 / (ns * 2**20), p95 / 1e6))
    for size, trials in data.items():
        throughput, tail = map(statistics.median, zip(*trials))
        print(f'{size}: median {throughput:.4f} MiB/s, p95 {tail:.3f} ms, trials {trials}')


EXT4_CUTS = ('native-ext4-cut', 'ordinary-ext4-cut', 'ordinary-ublk-ext4-reuse-cut')

PENDING_HEIGHT_CUTS = ('native-height-pending-cut', 'native-height-mixed-pending-cut')
PENDING_HEIGHT_REOPENS = tuple(p.removesuffix('cut') + 'recovery' for p in PENDING_HEIGHT_CUTS)


def ordinary_receipt_arms(opts, dst, disk):
    # The clean exported member was seeded by installed ublk. Alter only
    # selector copy bytes or the selected record's full digest, restoring the
    # exact predecessor bytes between arms. No writer executes in these boots.
    offsets = (282624, 286720, 290816)
    with disk.open('rb', buffering=0) as raw:
        raw.seek(offsets[0])
        choice = raw.read(RAW_CHOICE_BYTES)
        for offset in offsets[1:]:
            raw.seek(offset)
            if raw.read(RAW_CHOICE_BYTES) != choice:
                raise SystemExit('ordinary exported media has no unanimous receipt selector')
        generation, birth = struct.unpack_from('<QQ', choice)
        if generation < 2 or not birth:
            raise SystemExit('ordinary fixture must retain an older receipt in the log')
        raw.seek(294912)
        span = raw.read(16 * 1024 * 1024)
    positions = [m.start() for m in re.finditer(b'VLOSREC1', span)
                 if struct.unpack_from('<Q', span, m.start() + 16)[0] == birth
                 and span[m.start() + 56:m.start() + 64] == b'TFSPRCPT'
                 and span[m.start() + 96:m.start() + 104] == b'TFSPRC3\0']
    if len(positions) != 1:
        raise SystemExit('cannot find the exact selected receipt record to damage')
    (pos,) = positions
    payload_len = struct.unpack_from('<Q', span, pos + 24)[0]
    trailer = pos + 96 + payload_len + 16
    if span[trailer:trailer + 8] != b'VLOSINT4':
        raise SystemExit('missing selected receipt production-integrity trailer')
    digest = 294912 + trailer + 48
    bad_byte = bytes([span[trailer + 48] ^ 0x80])
    console = (dst / 'ordinary-native-refusal.console').read_text(errors='replace')
    previous = re.findall(r'^M3B:pre-seed-receipt=([0-9a-f]{432})$', console, re.M)
    if len(previous) != 1:
        raise SystemExit('missing exact earlier selector from before ublk writes')
    older = bytes.fromhex(previous[0])
    old_generation, old_birth = struct.unpack_from('<QQ', older)
    if not (0 < old_generation < generation and 0 < old_birth < birth):
        raise SystemExit('earlier captured selector is not a published predecessor')
    root_key = span[pos + 104:pos + 136]
    root = reservation = None
    named = map_root = leaf = data = None
    maps, leaves = {}, {}
    frame = 0
    while span[frame:frame + 8] == b'VLOSREC1':
        length = struct.unpack_from('<Q', span, frame + 24)[0]
        key = span[frame + 56:frame + 88]
        payload = frame + 96
        if key == root_key and span[payload:payload + 8] == b'TFSPOOL1':
            root = payload
        if struct.unpack_from('<Q', span, frame + 16)[0] == old_birth:
            if key != span[pos + 56:pos + 88] or span[payload:payload + 8] != b'TFSPRC3\0':
                raise SystemExit('earlier selector did not name an intact receipt frame')
        if span[payload:payload + 8] == b'TFSVOL02' and struct.unpack_from('<Q', span, payload + 18)[0] == 8388608:
            named = payload
        # These fixture arms nick one genuine referenced object in each
        # layer, identified by the final VolumeRoot key and unique pattern.
        if length == 4096 and span[payload:payload + length] == b'\x73' * length:
            data = payload
        if span[payload:payload + 8] == b'TFSVMAP1':
            maps[key] = payload
        if span[payload:payload + 8] == b'TFSVSP01':
            leaves[key] = payload
        if key[:8] == b'TFSPRGHW' and length == 64 and span[payload:payload + 8] == b'TFSPGH1\0':
            reservation = payload
        frame = payload + length + 16 + 112
    if root is None or reservation is None or old_root_len is None or span[frame:frame + 96] != bytes(96):
        raise SystemExit('missing exact root, reservation or clean Store terminator')
    if named is None:
        raise SystemExit('missing named volume root in exported fixture')
    map_root = maps[span[named + 66:named + 98]]
    entries = struct.unpack_from('<H', span, map_root + 11)[0]
    leaf_refs = [span[r + 1:r + 33] for r in range(map_root + 13, map_root + 13 + entries * 65, 65)
                 if span[r] == 7]
    if len(leaf_refs) != 1 or data is None:
        raise SystemExit('missing final leaf or unique last-block pattern in exported fixture')
    leaf = leaves[leaf_refs[0]]
    named_fault = 294912 + named
    root_fault, reservation_fault = 294912 + root, 294912 + reservation
    for suffix, changes, fault_offset in (
        ('witness', [(offset, bytes(RAW_CHOICE_BYTES)) for offset in offsets[:2]], None),
        ('bad-digest', [(digest, bad_byte)], digest),
        ('bad-root', [(root_fault, bytes([span[root] ^ 0x80]))], root_fault),
        ('bad-volume', [(named_fault, bytes([span[named] ^ 0x80]))], named_fault),
        *((f'bad-{kind}', [(294912 + at, bytes([span[at] ^ 0x80]))], 294912 + at)
          for kind, at in (('map', map_root), ('leaf', leaf), ('data', data))),
        ('mismatched-root', [(offset, older) for offset in offsets], root_fault),
        ('bad-reservation', [(reservation_fault, bytes([span[reservation] ^ 0x80]))], reservation_fault),
        ('no-choice', [(offset, bytes(RAW_CHOICE_BYTES)) for offset in offsets], None),
    ):
        originals = []
        try:
            with disk.open('r+b', buffering=0) as raw:
                for offset, replacement in changes:
                    raw.seek(offset)
                    original = raw.read(len(replacement))
                    if len(original) != len(replacement):
                        raise SystemExit('short read while staging a fixture arm')
                    originals.append((offset, original))
                    raw.seek(offset)
                    raw.write(replacement)
            boot(opts, dst, disk, f'ordinary-receipt-{suffix}', receipt_fault_offset=fault_offset)
        finally:
            with disk.open('r+b', buffering=0) as raw:
                for offset, original in originals:
                    raw.seek(offset)
                    raw.write(original)


def ordinary_write_prefix_arms(opts, dst, committed):
    """Reconstruct persistent selector prefixes from the real writer's records.

    This is not a cut during publication: the actual VM cut occurred after the
    final flush. The candidate append and witness are the exact persisted bytes
    of that cut, with only the designated normal copies set to their exact
    predecessor. The fresh guests exercise actual native admission and ublk.
    """
    offsets = (282624, 286720, 290816)
    width = RAW_CHOICE_BYTES
    console = (dst / 'ordinary-native-write-cut.console').read_text(errors='replace')
    previous = re.findall(r'^M3B:ordinary-before-write-choice=([0-9a-f]{432})$', console, re.M)
    if len(previous) != 1:
        raise SystemExit('missing exact predecessor selector before native write')
    old = bytes.fromhex(previous[0])
    older, birth = struct.unpack_from('<QQ', old)
    with committed.open('rb', buffering=0) as raw:
        choices = []
        for offset in offsets:
            raw.seek(offset)
            choices.append(raw.read(width))
    newer, new_birth = struct.unpack_from('<QQ', choices[0])
    if choices != [choices[0]] * len(offsets) or not (older and newer == older + 1 and 0 < birth < new_birth):
        raise SystemExit('native flush did not leave the exact successor selector in each slot')
    for suffix, restore in (
        ('prepared', offsets[:2]),
        ('first-normal', (offsets[(newer & 1) ^ 1],)),
    ):
        arm = dst / f'ordinary-write-prefix-{suffix}.raw'
        shutil.copyfile(committed, arm)
        with arm.open('r+b', buffering=0) as raw:
            for offset in restore:
                raw.seek(offset)
                if raw.write(old) != width:
                    raise SystemExit('short normal-selector write')
            os.fdatasync(raw.fileno())
        boot(opts, dst, arm, f'ordinary-write-prefix-{suffix}')


def ordinary_reservation_error(opts, dst, disk):
    boot(opts, dst, disk, 'ordinary-native-write-error-seed')
    before = disk.read_bytes()
    if struct.unpack_from('<Q', before, 274432 + 8)[0] != 1:
        raise SystemExit('reservation fault requires a genesis span')
    at = 294912  # Genesis append starts after the receipt witness area.
    while at + 96 < len(before) and before[at:at + 8] == b'VLOSREC1':
        size, = struct.unpack_from('<Q', before, at + 24)
        at += 96 + size + 16 + 112
    if before[at:at + 96] != bytes(96) or at // 4096 != (at + 383) // 4096:
        raise SystemExit('expected the first reservation refill to dirty one lower page')
    sector = (at // 4096) * 8
    rules = dst / 'ordinary-reservation-write-error.conf'
    rules.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                     f'sector = "{sector}"\n')
    boot(opts, dst, disk, 'ordinary-native-reservation-error-cut', blkdebug=rules, failed_sector=sector)
    if disk.read_bytes() != before:
        raise SystemExit('failed reservation refill changed the exported member')
    boot(opts, dst, disk, 'ordinary-native-write-error-reopen')


def ordinary_witness_error(opts, dst, disk):
    boot(opts, dst, disk, 'ordinary-native-write-error-seed')
    before = disk.read_bytes()
    offsets = (282624, 286720, 290816)
    witness = offsets[-1] // 512
    rules = dst / 'ordinary-witness-write-error.conf'
    rules.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                     f'sector = "{witness}"\n')
    boot(opts, dst, disk, 'ordinary-native-write-error-cut', blkdebug=rules)
    after = disk.read_bytes()
    if before == after or any(before[at:at + RAW_CHOICE_BYTES] != after[at:at + RAW_CHOICE_BYTES] for at in offsets):
        raise SystemExit('expected a durable append without any new selector after the witness write error')
    boot(opts, dst, disk, 'ordinary-native-write-error-reopen')


def ordinary_rollover_fault(opts, dst, disk, variant):
    span = (274432, 278528)
    seed_profile = {
        'ordinary-native-retained-fault': 'ordinary-native-retained-seed',
        'ordinary-native-mixed-fault': 'ordinary-native-mixed-seed',
    }.get(variant, 'ordinary-native-write-error-seed')
    boot(opts, dst, disk, seed_profile)
    with disk.open('rb') as raw:
        seed = [os.pread(raw.fileno(), 88, at) for at in span]
    if seed[0] != seed[1] or int.from_bytes(seed[0][8:16], 'little') != 1:
        raise SystemExit('rollover fault requires a settled genesis selection')
    for i, sector in enumerate(span):
        arm = dst / f'ordinary-rollover-selector-{i}.raw'
        shutil.copyfile(disk, arm)
        rules = dst / f'ordinary-rollover-selector-{i}.conf'
        rules.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                         f'sector = "{sector // 512}"\n')
        profile = 'ordinary-native-rollover-fault-cut'
        boot(opts, dst, arm, profile, blkdebug=rules, failed_sector=sector // 512)
        console = dst / f'{profile}.console'
        rows = re.findall(r'^M3B:ordinary-rollover-fault-acked=([1-9]\d*)$',
                          console.read_text(errors='replace'), re.M)
        with arm.open('rb') as raw:
            actual = [os.pread(raw.fileno(), 88, at) for at in span]
        expected = 512 if opts.ordinary_handoff_checkpoint else None
        if (len(rows) != 1 or int(rows[0]) >= 4096 or (expected is not None and int(rows[0]) != expected)
                or actual[i] != seed[i]
                or (actual[1 - i] == seed[1 - i]) != (i == 0)
                or (i == 1 and int.from_bytes(actual[0][8:16], 'little') != 2)):
            raise SystemExit(f'failed span selector unexpectedly changed authority; see {console}')
        for suffix in ('console', 'sha256.txt'):
            (dst / f'{profile}.{suffix}').rename(dst / f'ordinary-rollover-selector-{i}-cut.{suffix}')
        profile = {
            'ordinary-native-retained-fault': 'ordinary-native-retained-reopen',
            'ordinary-native-mixed-fault': 'ordinary-native-mixed-reopen',
        }.get(variant, 'ordinary-native-space-reopen')
        boot(opts, dst, arm, profile, ordinary_acked=int(rows[0]))
        for suffix in ('console', 'sha256.txt'):
            (dst / f'{profile}.{suffix}').rename(dst / f'ordinary-rollover-selector-{i}-reopen.{suffix}')


def ordinary_readonly_handoff(opts, dst, disk, profile, *, repeat=False):
    span = (274432, 278528)
    receipts = (282624, 286720, 290816)

    def read_at(path, offsets, length):
        with path.open('rb') as raw:
            return [os.pread(raw.fileno(), length, at) for at in offsets]

    predecessor = read_at(disk, span, 88)
    choice = read_at(disk, receipts, RAW_CHOICE_BYTES)
    if predecessor[0] != predecessor[1]:
        raise SystemExit('handoff fixture needs a settled descriptor')
    with disk.open('rb') as raw:
        tip = span_tip(raw.fileno(), predecessor[0])
    generation, descriptor, inventory_len = tip.generation, tip.offset, tip.size
    if tip.kind != ('full' if repeat else 'sealed'):
        raise SystemExit(f'handoff fixture has the wrong predecessor kind: {tip}')
    if repeat:
        check, native, ublk = '-check-inventory', '-native-updated', '-ublk-updated'
    else:
        check, native, ublk = '-check', '-native', '-ublk'
    successor = generation + 1
    publication_order = (successor % 2, generation % 2)
    for number, slot in enumerate(publication_order, 1):
        arm = dst / f'ordinary-handoff-selector-{number}.raw'
        shutil.copyfile(disk, arm)
        rules = dst / f'ordinary-handoff-selector-{number}.conf'
        sector = span[slot] // 512
        rules.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                         f'sector = "{sector}"\n')
        label = f'ordinary-handoff-selector-{number}'
        boot(opts, dst, arm, profile + '-selector-error', blkdebug=rules, log_name=label)
        observed = read_at(arm, span, 88)
        generations = [struct.unpack_from('<Q', row, 8)[0] for row in observed]
        if observed[slot] != predecessor[slot] or generations[1-slot] != (generation if number == 1 else successor):
            raise SystemExit(f'failed selector did not leave the expected old/split choice: {label}')
        if read_at(arm, receipts, RAW_CHOICE_BYTES) != choice:
            raise SystemExit(f'handoff attempted to replace the Pool receipt: {label}')
        if repeat:
            # Keep the predecessor metadata itself intact when staging a
            # successor, including on the split where either copy is useful.
            length = 4096 + inventory_len
            if read_at(arm, (descriptor,), length) != read_at(disk, (descriptor,), length):
                raise SystemExit(f'handoff overwrote predecessor inventory: {label}')
        boot(opts, dst, arm, profile + ublk, log_name=label + '-recover')
        boot(opts, dst, arm, profile + (check if number == 1 else native),
             log_name=label + '-check')
        arm.unlink()
    boot(opts, dst, disk, profile + '-prepare')
    settled = read_at(disk, span, 88)
    if settled[0] != settled[1]:
        raise SystemExit('handoff did not leave matching span selectors')
    with disk.open('rb') as raw:
        selected = span_tip(raw.fileno(), settled[0])
    if selected.generation != successor or selected.kind != 'full':
        raise SystemExit(f'handoff did not select the expected unheld inventory: {selected}')
    if read_at(disk, receipts, RAW_CHOICE_BYTES) != choice:
        raise SystemExit('settled handoff did not preserve the exact selected receipt')
    boot(opts, dst, disk, profile + native)
    boot(opts, dst, disk, profile + ublk, log_name=profile + '-handback')

def exercise(opts, dst, profile):
    prefixes = profile == 'ordinary-native-write-prefix'
    if prefixes:
        profile = 'ordinary-native-write-cut'
    disk = dst / f'{profile}.raw'
    disk_mib = 128 if profile.startswith('compare-') or profile in ('native-flush-trace', 'native-replay-trace', 'native-checkpoint-error-cut') else 96 if profile.startswith('cost-') else 64
    if profile in ('native-ext4-cut', 'ordinary-ext4-cut', 'native-flat-promotion-cut', 'native-zero-cut',
                   'native-height-cut', 'native-height-mixed-cut', *PENDING_HEIGHT_CUTS):
        disk_mib = 128
    if profile == 'ordinary-native-refusal':
        disk_mib = 768
    if profile == 'ordinary-native-space-cut' or opts.ordinary_wide_catalog:
        disk_mib = 128
    if opts.compare_ordinary_zvol:
        disk_mib = 128
    with disk.open('xb') as image:
        image.truncate(disk_mib * 1024 * 1024)
    if profile == 'steady-zvol-cut':
        # Present a 128 MiB explicit partition to avoid the ZFS whole-disk
        # label/udev path in the initramfs. The other arm uses a raw member.
        with disk.open('r+b') as image:
            image.truncate(130 * 1024 * 1024)
        sp.run(['sfdisk', '--quiet', '--no-reread', '--no-tell-kernel', disk], check=True,
               text=True, input='label: gpt\nunit: sectors\n\nstart=2048, size=262144\n')
    if profile == 'ordinary-native-split':
        boot(opts, dst, disk, 'ordinary-native-split-seed')
        seed = disk.read_bytes()
        needle = b''.join(bytes([value]) * 4096 for value in range(160, 176))
        at = seed.find(needle)
        if (at < 96 or seed.find(needle, at + 1) != -1 or seed[at - 96:at - 88] != b'VLOSREC1'
                or struct.unpack_from('<Q', seed, at - 72)[0] != len(needle)):
            raise SystemExit('seed did not retain the last split 64 KiB allocation')
        del seed
        boot(opts, dst, disk, 'ordinary-native-split-check')
        # Change an unreferenced slice in a selected body near the end. The
        # full backing record must still be verified, not just its slices.
        with disk.open('r+b', buffering=0) as raw:
            offset = at + 4096
            original = os.pread(raw.fileno(), 1, offset)
            if len(original) != 1 or os.pwrite(raw.fileno(), bytes([original[0] ^ 0x80]), offset) != 1:
                raise SystemExit('short split fixture mutation')
            os.fdatasync(raw.fileno())
            try:
                boot(opts, dst, disk, 'ordinary-native-split-corrupt', receipt_fault_offset=at)
            finally:
                if os.pwrite(raw.fileno(), original, offset) != 1:
                    raise SystemExit('short split fixture restoration')
                os.fdatasync(raw.fileno())
        boot(opts, dst, disk, 'ordinary-native-split-check', log_name='ordinary-native-split-restored')
        boot(opts, dst, disk, 'ordinary-native-split-live-damage', receipt_fault_offset=at + 4096)
        return
    if profile == 'ordinary-ublk-scatter':
        boot(opts, dst, disk, profile + '-seed')
        for trial in range(1, 4):
            boot(opts, dst, disk, profile + '-cost', log_name=f'{profile}-cost-{trial}')
        body = b''.join(bytes([value]) * 4096 for value in (0x89, 0x8a, 0x8b))
        media = disk.read_bytes()
        at = media.find(body)
        if (at < 96 or media.find(body, at + 1) != -1 or media[at-96:at-88] != b'VLOSREC1'
                or struct.unpack_from('<Q', media, at - 72)[0] != len(body)):
            raise SystemExit('fixture did not bind the fourth allocation')
        del media
        boot(opts, dst, disk, profile + '-damage', receipt_fault_offset=at + 2 * 4096)
        boot(opts, dst, disk, profile + '-cost', log_name=f'{profile}-restored')
        return
    if profile == 'ordinary-native-serial-over-budget':
        boot(opts, dst, disk, profile + '-seed')
        boot(opts, dst, disk, profile + '-check', log_name=profile + '-clean')
        boot(opts, dst, disk, profile + '-prepare', log_name=profile + '-prepare-clean')
        boot(opts, dst, disk, profile + '-native', log_name=profile + '-native-clean')
        disk.unlink()
        with disk.open('xb') as raw:
            raw.truncate(64 * 1024**2)
        boot(opts, dst, disk, profile + '-cut')
        boot(opts, dst, disk, profile + '-ublk')
        boot(opts, dst, disk, profile + '-check', log_name=profile + '-recovered')
        ordinary_readonly_handoff(opts, dst, disk, profile)
        return
    if profile == 'ordinary-native-repeat-readonly-handoff':
        boot(opts, dst, disk, 'ordinary-native-range-seed')
        handoff = 'ordinary-native-serial-over-budget'
        boot(opts, dst, disk, handoff + '-prepare', log_name=profile + '-first-prepare')
        boot(opts, dst, disk, handoff + '-native', log_name=profile + '-first-native')
        boot(opts, dst, disk, handoff + '-update')
        boot(opts, dst, disk, handoff + '-check-inventory')
        # Fail on the clean command first if the regression is present.
        clean = dst / 'repeat-clean.raw'
        shutil.copyfile(disk, clean)
        boot(opts, dst, clean, handoff + '-prepare', log_name=profile + '-clean-prepare')
        boot(opts, dst, clean, handoff + '-native-updated', log_name=profile + '-clean-native')
        clean.unlink()
        ordinary_readonly_handoff(opts, dst, disk, handoff, repeat=True)
        return
    if profile == 'ordinary-ublk-ext4-reuse-cut':
        peer = None
        if opts.ordinary_ext4_mirror:
            peer = dst / f'{profile}-peer.raw'
            with peer.open('xb') as image:
                image.truncate(disk.stat().st_size)

        def span_selection(member):
            with member.open('rb') as raw:
                first, second = [os.pread(raw.fileno(), 88, at) for at in (274432, 278528)]
                if first != second or first[:8] != b'TFRAWSEL':
                    raise SystemExit('ext4 reuse needs settled raw span selectors')
                return span_tip(raw.fileno(), first)

        members = (disk,) if peer is None else (disk, peer)
        boot(opts, dst, disk, 'ordinary-ublk-ext4-reuse-seed', peer=peer)
        before = [span_selection(member).generation for member in members]
        boot(opts, dst, disk, profile, peer=peer)
        for member, generation in zip(members, before):
            selected = span_selection(member)
            if selected.generation < generation + 2 or selected.kind != 'full':
                raise SystemExit(f'ext4 reuse did not select an unheld inventory on {member.name}: {selected}')
            print(f'{member.name}: ordinary ext4 raw span selection: {generation} -> {selected}')
        boot(opts, dst, disk, 'ordinary-ublk-ext4-reuse-recover', peer=peer)
        boot(opts, dst, disk, 'ordinary-ublk-ext4-reuse-retained', peer=peer)
        return
    if profile == 'ordinary-native-range-io-error':
        boot(opts, dst, disk, 'ordinary-native-range-seed')
        boot(opts, dst, disk, profile)
        return
    if profile == 'ordinary-native-range':
        boot(opts, dst, disk, 'ordinary-native-range-seed')
        for trial in range(1, 4):
            boot(opts, dst, disk, 'ordinary-native-range-cost', log_name=f'ordinary-native-range-cost-{trial}')
        if not opts.ordinary_range_stock:
            boot(opts, dst, disk, 'ordinary-native-range-damage')
        return
    if profile == 'ordinary-native-read':
        boot(opts, dst, disk, 'ordinary-native-write-error-seed')
        with disk.open('rb') as raw:
            before = hashlib.file_digest(raw, 'sha256').digest()
        for trial in range(3):
            boot(opts, dst, disk, 'ordinary-native-read-cost')
            for suffix in ('console', 'sha256.txt'):
                (dst / f'ordinary-native-read-cost.{suffix}').rename(dst / f'ordinary-native-read-cost-{trial + 1}.{suffix}')
        boot(opts, dst, disk, 'ordinary-native-read-damage')
        with disk.open('rb') as raw:
            if hashlib.file_digest(raw, 'sha256').digest() != before:
                raise SystemExit('read-only test changed the member')
        return
    if profile == 'ordinary-native-write-error':
        return ordinary_witness_error(opts, dst, disk)
    if profile == 'ordinary-native-reservation-error':
        return ordinary_reservation_error(opts, dst, disk)
    if profile in ('ordinary-native-rollover-fault', 'ordinary-native-retained-fault', 'ordinary-native-mixed-fault'):
        return ordinary_rollover_fault(opts, dst, disk, profile)
    if profile not in ('ordinary-native-refusal', 'ordinary-native-write', 'ordinary-native-write-cut', 'ordinary-native-write-repeat-cut', 'ordinary-native-space-cut', 'ordinary-native-rollover-cut', 'ordinary-native-reuse-cut', 'ordinary-native-retained-cut', 'ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut', 'ordinary-ext4-cut', 'steady-zvol-cut'):
        sp.run(['mkfs.ext4', '-q', '-F', disk], check=True)
    root = boot(opts, dst, disk, profile)
    if profile == 'steady-zvol-cut':
        boot(opts, dst, disk, 'steady-zvol-recovery')
    if profile == 'ordinary-native-refusal':
        boot(opts, dst, disk, 'ordinary-custody-unfenced')
        ordinary_receipt_arms(opts, dst, disk)
    if prefixes:
        ordinary_write_prefix_arms(opts, dst, disk)
    if profile in ('ordinary-native-write', 'ordinary-native-write-cut'):
        boot(opts, dst, disk, 'ordinary-native-write-reopen')
    if profile == 'ordinary-native-write-repeat-cut':
        boot(opts, dst, disk, 'ordinary-native-write-repeat-reopen')
    if profile == 'ordinary-ext4-cut':
        boot(opts, dst, disk, 'ordinary-ext4-recovery')
    if profile in ('ordinary-native-rollover-cut', 'ordinary-native-reuse-cut', 'ordinary-native-retained-cut', 'ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut'):
        writes = 4096 if profile == 'ordinary-native-rollover-cut' else 12288
        with disk.open('rb') as image:
            image.seek(274432)
            first = image.read(88)
            image.seek(278528)
            second = image.read(88)
        generation = int.from_bytes(first[8:16], 'little')
        if first != second or not first.startswith(b'TFRAWSEL') or generation < 3:
            raise SystemExit(f'expected two completed span transitions from generation 1, got {generation}; see {dst}')
        print(f'M3B-host: ordinary-rollover generation={generation}, exact matching selectors')
        if profile in ('ordinary-native-reuse-cut', 'ordinary-native-retained-cut', 'ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut'):
            # This level-zero four-object overwrite publishes a block and
            # ten distinct v3 frames (96-byte header, 16-byte footer and
            # 112-byte trailer each), not counting reservation refills.
            # Even without metadata payloads the unique births exceed the
            # size of the ordinary 64 MiB reuse fixture.
            with disk.open('rb') as image:
                image.seek(int.from_bytes(first[16:24], 'little'))
                descriptor = image.read(80)
                window, end = struct.unpack_from('<QQ', descriptor, 16)
                image.seek(window)
                last_birth = None
                while image.tell() + 96 <= end:
                    header = image.read(96)
                    if header == bytes(96):
                        break
                    if (header[:8] != b'VLOSREC1' or
                            struct.unpack_from('<H', header, 8)[0] != 3 or
                            struct.unpack_from('<Q', header, 88)[0] != generation):
                        raise SystemExit('reuse cut did not leave the expected v3 append')
                    birth, size = struct.unpack_from('<QQ', header, 16)
                    if last_birth is not None and birth != last_birth + 1:
                        raise SystemExit('reuse cut append has an invalid birth frontier')
                    last_birth = birth
                    image.seek(size + 16 + 112, os.SEEK_CUR)
            born = writes * 10
            minimum = writes * 4096 + born * (96 + 16 + 112)
            if opts.ordinary_wide_catalog:
                # 32 empty filesystem siblings, the mounted sibling, the
                # volume, its snapshot and clone: at least 36 root rows.
                # Each overwrite adds that root plus five v3 receipts.
                minimum += writes * (36 * 97 + 5 * 269)
            if last_birth is None or last_birth <= born or (not opts.compare_ordinary_zvol and minimum <= disk.stat().st_size):
                raise SystemExit('reuse workload did not exceed the member with unique v3 births')
            print(f'M3B-host: minimum append bytes={minimum}, member bytes={disk.stat().st_size}, final birth={last_birth}')
        boot(opts, dst, disk, 'ordinary-native-rollover-reopen', ordinary_acked=writes)
        reopen = {
            'ordinary-native-retained-cut': 'ordinary-native-retained-reopen',
            'ordinary-native-mixed-cut': 'ordinary-native-mixed-reopen',
            'ordinary-native-mixed-cycle-cut': 'ordinary-native-mixed-reopen',
            'ordinary-native-mixed-changed-cut': 'ordinary-native-mixed-changed-reopen',
        }.get(profile, 'ordinary-native-space-reopen')
        boot(opts, dst, disk, reopen, ordinary_acked=writes)
    if profile == 'ordinary-native-space-cut':
        console = (dst / f'{profile}.console').read_text(errors='replace')
        rows = re.findall(r'^M3B:ordinary-full-acked=([1-9]\d*)$', console, re.M)
        retries = re.findall(r'^M3B:ordinary-retry-full-acked=([1-9]\d*)$', console, re.M)
        if len(rows) != 1 or rows != retries or not 1 < int(rows[0]) < 8192:
            raise SystemExit(f'ordinary writer failed to report the same exact limit twice; see {dst}')
        boot(opts, dst, disk, 'ordinary-native-pins-reopen', ordinary_acked=int(rows[0]))
    if profile in PENDING_HEIGHT_CUTS:
        recovery = profile.removesuffix('cut') + 'recovery'
        seed_generation = None
        if opts.height_recut:
            text = (dst / f'{profile}.console').read_text(errors='replace')
            rows = re.findall(r'^M3B:height-base-generation=([1-9]\d*)$', text, re.M)
            parents = re.findall(r'^M3B:height-intent-base-root=([a-f0-9]{64})$', text, re.M)
            if len(rows) != 1 or len(parents) != 1 or parents[0] == root:
                raise SystemExit(f'height recut lacks the exact native takeover root; see {dst}')
            root = parents[0]
            seed_generation = int(rows[0])
            boot(opts, dst, disk, recovery + '-recut', root, seed_generation)
        boot(opts, dst, disk, recovery, root, seed_generation)
    elif root is not None:
        boot(opts, dst, disk, 'compare-native-clean-reopen', root)
    if opts.replayable and profile == 'compare-zvol-checkpoint':
        boot(opts, dst, disk, 'compare-zvol-clean-reopen')
    if profile == 'native-cut':
        boot(opts, dst, disk, 'ublk-recovery')
    if profile == 'native-ext4-cut' and not (opts.expect_native_shape_refusal or opts.expect_native_flat_refusal):
        boot(opts, dst, disk, 'native-ext4-recovery')
    if profile == 'native-zero-cut' and not opts.expect_native_zero_refusal:
        boot(opts, dst, disk, 'native-zero-recovery')
    if profile in ('native-height-cut', 'native-height-mixed-cut'):
        boot(opts, dst, disk, profile.removesuffix('cut') + 'recovery')
    if profile == 'native-flat-promotion-cut':
        boot(opts, dst, disk, 'native-flat-promotion-recovery')
    if profile == 'native-checkpoint-error-cut':
        boot(opts, dst, disk, 'native-checkpoint-error-recovery')
    if profile == 'native-indexed-cut':
        boot(opts, dst, disk, 'indexed-recovery')
    if profile.startswith(('cost-', 'compare-')) and profile.endswith('-cut'):
        boot(opts, dst, disk, profile.removesuffix('cut') + 'recovery')


def boot(opts, dst, disk, profile, expected_root=None, seed_generation=None, receipt_fault_offset=None,
         blkdebug=None, ordinary_acked=None, failed_sector=None, log_name=None, peer=None):
    log_name = log_name or profile
    console = dst / f'{log_name}.console'
    start = time.monotonic()
    argv = ['qemu-system-x86_64', '-machine', f'q35,accel={opts.accel}',
            '-cpu', 'host' if opts.accel == 'kvm' else 'max', '-smp', '2', '-m', '768',
            '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
            '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel,
            '-initrd', opts.boot_image, '-append', f'console=ttyS0 rdinit=/init loglevel=5 panic=-1 tidefs_m3b={profile}'
            + (' bdev_allow_write_mounted=0' if profile.startswith(('ordinary-native-', 'ordinary-receipt-', 'ordinary-write-prefix-', 'ordinary-ext4-')) else '')
            + (f' tidefs_m3b_receipt_fault_offset={receipt_fault_offset}' if receipt_fault_offset is not None else '')
            + (' tidefs_m3b_ordinary_write_refusal=1' if opts.expect_ordinary_native_write_refusal else '')
            + (' tidefs_m3b_ext4_mirror=1' if peer is not None else '')
            + (f' tidefs_m3b_ext4_mounted={opts.ordinary_ext4_mounted}'
               if opts.ordinary_ext4_mounted else '')
            + (' bdev_allow_write_mounted=1' if profile == 'ordinary-custody-unfenced' else '')
            + (' tidefs_m3b_ordinary_attribution=1' if opts.ordinary_attribution and
               profile == 'ordinary-native-reuse-cut' else '')
            + (' tidefs_m3b_ordinary_wide=1' if opts.ordinary_wide_catalog else '')
            + (' tidefs_m3b_ordinary_handoff=1' if opts.ordinary_handoff_checkpoint else '')
            + (' tidefs_m3b_replayable=1' if opts.replayable else '')
            + (' tidefs_m3b_zero_refusal=1' if opts.expect_native_zero_refusal and profile == 'native-zero-cut' else '')
            + (' tidefs_m3b_without_tail=1' if opts.without_index_seeding and profile == 'native-ext4-cut' else '')
            + (' tidefs_m3b_flat_refusal=1' if opts.expect_native_flat_refusal and profile == 'native-ext4-cut' else '')
            + (' tidefs_m3b_shape_refusal=1' if opts.expect_native_shape_refusal and profile == 'native-ext4-cut' else '')
            + (' tidefs_m3b_aio=1' if opts.aio_dsync else '')
            + (f' tidefs_m3b_height_recut={opts.height_recut}' if opts.height_recut else '')
            + (f' tidefs_m3b_height_base={seed_generation}' if seed_generation is not None else '')
            + (f' tidefs_m3b_digest={expected_root}' if expected_root else '')
            + (f' tidefs_m3b_ordinary_acked={ordinary_acked}' if ordinary_acked is not None else ''),
            '-drive', f'if=none,id=member,format=raw,file={disk if blkdebug is None else f"blkdebug:{blkdebug}:{disk}"},cache=none,werror=report',
            '-device', 'virtio-blk-pci,drive=member,serial=tidefs-m3b-test']
    if peer is not None:
        argv.extend(('-drive', f'if=none,id=peer,format=raw,file={peer},cache=none,werror=report',
                     '-device', 'virtio-blk-pci,drive=peer,serial=tidefs-m3b-peer'))
    recut = profile.endswith('-recut')
    cut = recut or profile.endswith('-cut') and not (profile == 'native-ext4-cut' and (
        opts.expect_native_shape_refusal or opts.expect_native_flat_refusal))
    if profile == 'native-zero-cut' and opts.expect_native_zero_refusal:
        cut = False
    if cut:
        ack = {
            'ordinary-native-write-cut': b'M3B:ordinary-native-write-flush-acked',
            'ordinary-native-serial-over-budget-cut': b'M3B:ordinary-wide-flush-acked',
            'ordinary-native-write-repeat-cut': b'M3B:ordinary-native-write-flush-acked',
            'ordinary-native-space-cut': b'M3B:ordinary-space-refused-without-media-change',
            'ordinary-native-rollover-cut': b'M3B:ordinary-rollover-live-exact',
            'ordinary-native-reuse-cut': b'M3B:ordinary-reuse-live-exact',
            'ordinary-native-retained-cut': b'M3B:ordinary-reuse-live-exact',
            'ordinary-native-mixed-cut': b'M3B:ordinary-reuse-live-exact',
            'ordinary-native-mixed-cycle-cut': b'M3B:ordinary-reuse-live-exact',
            'ordinary-native-mixed-changed-cut': b'M3B:ordinary-reuse-live-exact',
            'ordinary-native-rollover-fault-cut': b'M3B:ordinary-rollover-selector-error-fenced',
            'ordinary-native-write-error-cut': b'M3B:ordinary-native-witness-error-fenced',
            'ordinary-native-reservation-error-cut': b'M3B:ordinary-native-reservation-error-fenced',
            'compare-zvol-cut': b'M3B:zvol-write-flush-acked',
            'steady-zvol-cut': b'M3B:steady-zvol-live-exact',
            'native-ext4-cut': b'M3B:native-ext4-rename-synced',
            'ordinary-ext4-cut': b'M3B:native-ext4-rename-synced',
            'ordinary-ublk-ext4-reuse-cut': b'M3B:ext4-reuse-cut-ready',
            'native-zero-cut': b'M3B:native-zero-final-flush-acked',
            'native-height-cut': b'M3B:native-height-final-flush-acked',
            'native-height-mixed-cut': b'M3B:native-height-final-flush-acked',
            'native-flat-promotion-cut': b'M3B:native-promotion-final-flush-acked',
            'native-checkpoint-error-cut': b'M3B:native-checkpoint-failed-and-fenced',
            **dict.fromkeys(PENDING_HEIGHT_CUTS, b'M3B:native-height-first-flush-acked'),
        }.get(profile, b'M3B:native-write-flush-acked')
        event = b'M3B-host: SIGKILL QEMU after ext4 file and directory fsync' if profile in EXT4_CUTS else None
        if profile in ('ordinary-native-write-error-cut', 'ordinary-native-reservation-error-cut', 'ordinary-native-rollover-fault-cut'):
            event = b'M3B-host: SIGKILL QEMU after failed native write'
        if recut:
            ack = f'M3B:height-recut-{opts.height_recut} generation={seed_generation + 1}'.encode()
            event = b'M3B-host: SIGKILL QEMU during cold height replay'
        cut_at_ack(argv, console, ack, checkpoint_error=profile == 'native-checkpoint-error-cut', event_label=event)
    elif profile in ('ordinary-native-read-damage', 'ordinary-native-range-damage'):
        ordinary_read_damage(argv, console, disk, range_test=profile == 'ordinary-native-range-damage')
    elif profile in ('ordinary-native-split-live-damage', 'ordinary-ublk-scatter-damage'):
        mutate_during_read(argv, console, disk, {'body': receipt_fault_offset})
    else:
        with console.open('xb') as log:
            sp.run(argv, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, timeout=100, check=True)
    lines = console.read_text(errors='replace').splitlines()
    markers = ['M3B:ublk-flushed-verified-detached', 'M3B:stale-digest-refused', 'M3B:active-writer-refused',
               'M3B:native-read-exact-bytes-and-holes', 'M3B:released-native-inode-pin', 'M3B:exit=0']
    if profile.startswith('ordinary-ublk-scatter-'):
        markers = ['M3B:ordinary-scatter-exact', 'M3B:exit=0']
        if profile.endswith('-damage'):
            markers.append('M3B:ordinary-scatter-damaged-no-bytes')
        if profile.endswith('-cost'):
            samples = [line for line in lines if re.fullmatch(
                r'M3B:ordinary-scatter-cost reads=2048 elapsed_ns=[1-9]\d* p95_ns=[1-9]\d*', line)]
            if len(samples) != 1:
                raise SystemExit(f'incomplete scatter timings; see {console}')
    if profile in ('ordinary-native-split-seed', 'ordinary-native-split-check'):
        markers = ['M3B:ordinary-split-exact blocks=6144', 'M3B:exit=0']
        if profile.endswith('-check'):
            markers.append('M3B:ordinary-split-member-unchanged')
    if profile == 'ordinary-native-split-corrupt':
        markers = ['M3B:ordinary-split-corruption-refused', 'M3B:ordinary-split-member-unchanged', 'M3B:exit=0']
    if profile == 'ordinary-native-split-live-damage':
        markers = ['M3B:ordinary-split-live-damaged-no-bytes', 'M3B:ordinary-split-member-unchanged', 'M3B:exit=0']
        if lines.count('M3B:ordinary-split-exact blocks=6144') != 2:
            raise SystemExit(f'incomplete split live checks; see {console}')
    if profile == 'ordinary-native-split-check':
        timing = r'M3B:ordinary-split-cost reads=2048 elapsed_ns=[1-9]\d* p95_ns=[1-9]\d*'
        if sum(re.fullmatch(timing, line) is not None for line in lines) != 1:
            raise SystemExit(f'incomplete split timings; see {console}')
    if profile.startswith('ordinary-native-serial-over-budget-'):
        if profile.endswith(('-check', '-check-inventory')):
            markers = ['M3B:ordinary-serial-refused-member-unchanged', 'M3B:exit=0']
        elif profile.endswith('-prepare'):
            markers = ['M3B:ordinary-handoff-inventory-exported', 'M3B:exit=0']
        elif profile.endswith('-selector-error'):
            markers = ['M3B:ordinary-handoff-selector-error-withheld-export', 'M3B:exit=0']
        elif profile.endswith('-seed'):
            markers = ['M3B:ordinary-handoff-live-owner-refused', 'M3B:exit=0']
        elif profile.endswith('-native'):
            markers = ['M3B:ordinary-range-exact blocks=2048',
                       'M3B:ordinary-handoff-native-exact-member-unchanged', 'M3B:exit=0']
        elif profile.endswith('-native-updated'):
            markers = ['M3B:ordinary-range-updated-exact blocks=2048',
                       'M3B:ordinary-handoff-native-exact-member-unchanged', 'M3B:exit=0']
        elif profile.endswith(('-update', '-ublk-updated')):
            markers = ['M3B:ordinary-range-updated-exact blocks=2048', 'M3B:exit=0']
        elif profile.endswith('-cut'):
            markers = ['M3B:ordinary-range-exact blocks=2048', 'M3B:ordinary-wide-flush-acked',
                       'M3B-host: SIGKILL QEMU after block flush']
        else:
            markers = ['M3B:ordinary-range-exact blocks=2048', 'M3B:exit=0']
    if profile.startswith(('ordinary-native-range-', 'ordinary-zvol-range-')):
        exact = 'M3B:ordinary-range-exact blocks=2048'
        markers = ['M3B:exit=0']
        if profile.startswith('ordinary-native-range-') and not profile.endswith('-seed'):
            markers += ['M3B:ordinary-range-member-unchanged',
                        f'M3B:ordinary-range-request-limit={4 if opts.ordinary_range_stock else 128}']
        fault = profile.endswith(('-damage', '-io-error'))
        if fault:
            markers.append('M3B:ordinary-range-damaged-no-bytes')
        if profile.endswith('-io-error'):
            markers.append('M3B:ordinary-range-lower-error-observed')
        if lines.count(exact) != (2 if fault else 1):
            raise SystemExit(f'incomplete full range data verification; see {console}')
        if profile.endswith('-cost'):
            samples = [int(m[1]) for line in lines if (m := re.fullmatch(RANGE_TIMINGS, line))]
            if samples != [1, 32]:
                raise SystemExit(f'incomplete range timings; see {console}')
    if profile in ('ordinary-native-read-cost', 'ordinary-native-read-damage'):
        markers = ['M3B:ordinary-exact blocks=2048', 'M3B:ordinary-read-member-unchanged', 'M3B:exit=0']
        if profile == 'ordinary-native-read-cost':
            times = [int(m[1]) for line in lines if (m := re.fullmatch(
                r'M3B:ordinary-read-cost multi=([01]) reads=8192 elapsed_ns=[1-9]\d* p95_ns=[1-9]\d*', line))]
            if times != [0, 1]:
                raise SystemExit(f'incomplete exact read timings; see {console}')
        else:
            exact = markers.pop(0)
            if lines.count('M3B:ordinary-read-damaged-no-bytes') != 2 or lines.count(exact) != 3:
                raise SystemExit(f'incomplete live damage and restoration checks; see {console}')
    if profile == 'ordinary-native-refusal':
        markers = ['M3B:ordinary-ublk-seed-exported', 'M3B:ordinary-ublk-reopen-exported',
                   'M3B:ordinary-native-cli-unavailable',
                   'M3B:ordinary-held-writer-refused', 'M3B:ordinary-invalid-names-refused', 'M3B:ordinary-native-exact-read-only',
                   'M3B:ordinary-native-reload-cycles=16', 'M3B:ordinary-custody-released-after-drain',
                   'M3B:blank-raw-export-control', 'M3B:ordinary-raw-refused-live',
                   'M3B:ordinary-raw-refused-primary', 'M3B:ordinary-raw-refused-backup',
                   'M3B:ordinary-raw-member-unchanged',
                   'M3B:ordinary-member-still-exported-after-detach', 'M3B:exit=0']
        if (lines.count('M3B:ordinary-exact blocks=2048') != 19
                or lines.count('M3B:ordinary-exact blocks=4096') != 1):
            raise SystemExit(f'ordinary ublk and native did not verify every block; see {console}')
    if profile in ('ordinary-native-write', 'ordinary-native-write-cut', 'ordinary-native-write-repeat-cut'):
        markers = ['M3B:ordinary-write-predecessor-exported', 'M3B:exit=0']
        if opts.expect_ordinary_native_write_refusal:
            markers += ['M3B:ordinary-native-write-refused-read-only',
                        'M3B:ordinary-native-write-refusal-member-unchanged']
        else:
            markers += ['M3B:ordinary-native-write-refused-live-owner',
                        'M3B:ordinary-native-write-flush-acked']
        if profile.endswith('-cut'):
            markers.remove('M3B:exit=0')
            markers.append('M3B-host: SIGKILL QEMU after block flush')
            if any(line.startswith('M3B:exit=') for line in lines):
                raise SystemExit(f'ordinary writer exited before cut; see {console}')
        reads = 2 if opts.expect_ordinary_native_write_refusal or profile == 'ordinary-native-write-cut' else 3
        if profile == 'ordinary-native-write-repeat-cut':
            markers.append('M3B:ordinary-repeat-live-exact')
        if lines.count('M3B:ordinary-exact blocks=2048') != reads:
            raise SystemExit(f'ordinary predecessor or live readback incomplete; see {console}')
    if profile.startswith('ordinary-write-prefix-'):
        which = 'predecessor' if profile.endswith('-prepared') else 'successor'
        markers = ['M3B:ordinary-prefix-native-write-refused-member-unchanged',
                   f'M3B:ordinary-prefix-ublk-recovered-{which}',
                   'M3B:ordinary-exact blocks=2048', 'M3B:exit=0']
    if profile == 'ordinary-native-write-repeat-reopen':
        markers = ['M3B:ordinary-ublk-reopened-native-repeat', 'M3B:ordinary-exact blocks=2048', 'M3B:exit=0']
    if profile == 'ordinary-native-write-reopen':
        marker = ('M3B:ordinary-ublk-reopened-predecessor' if opts.expect_ordinary_native_write_refusal
                  else 'M3B:ordinary-ublk-reopened-native-write')
        markers = [marker, 'M3B:ordinary-exact blocks=2048', 'M3B:exit=0']
    if profile.startswith('ordinary-receipt-'):
        markers = [f'M3B:{profile}', 'M3B:exit=0']
    if profile == 'ordinary-custody-unfenced':
        markers = ['M3B:ordinary-custody-unfenced-refused', 'M3B:exit=0']
    if profile == 'native-rw':
        markers = ['M3B:native-writer-excludes-alternate-name', 'M3B:native-write-flush-acked',
                   'M3B:ublk-reopened-native-write', 'M3B:exit=0']
    if profile.endswith('-cut') and profile not in ('ordinary-ublk-ext4-reuse-cut', 'ordinary-native-serial-over-budget-cut', 'ordinary-native-write-cut', 'ordinary-native-write-error-cut', 'ordinary-native-reservation-error-cut', 'ordinary-native-write-repeat-cut', 'ordinary-native-space-cut', 'ordinary-native-rollover-cut', 'ordinary-native-reuse-cut', 'ordinary-native-retained-cut', 'ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut', 'ordinary-native-rollover-fault-cut', 'ordinary-ext4-cut', 'steady-zvol-cut'):
        markers = ['M3B:native-writer-excludes-alternate-name', 'M3B:native-write-flush-acked',
                   'M3B-host: SIGKILL QEMU after block flush']
        if cut and any(line.startswith('M3B:exit=') for line in lines):
            raise SystemExit(f'native writer exited before cut; see {console}')
    if profile in ('ordinary-native-write-error-seed', 'ordinary-native-retained-seed'):
        markers = ['M3B:ordinary-write-predecessor-exported', 'M3B:ordinary-exact blocks=2048', 'M3B:exit=0']
        if profile == 'ordinary-native-retained-seed':
            markers.append('M3B:ordinary-snapshot-and-clone-created')
    if profile in ('ordinary-native-write-error-cut', 'ordinary-native-reservation-error-cut'):
        kind = 'witness' if profile == 'ordinary-native-write-error-cut' else 'reservation'
        markers = ['M3B:ordinary-exact blocks=2048', f'M3B:ordinary-native-{kind}-error-fenced',
                   'M3B-host: SIGKILL QEMU after failed native write']
        if any(line.startswith('M3B:exit=') or line == 'M3B:ordinary-native-write-flush-acked' for line in lines):
            raise SystemExit(f'native writer acknowledged or exited before error cut; see {console}')
        sector = 568 if failed_sector is None else failed_sector
        if not any(f'I/O error, dev vda, sector {sector} ' in line and '(WRITE)' in line for line in lines):
            raise SystemExit(f'missing lower injected write error at sector {sector}; see {console}')
    if profile == 'ordinary-native-write-error-reopen':
        markers = ['M3B:ordinary-ublk-reopened-predecessor', 'M3B:ordinary-exact blocks=2048', 'M3B:exit=0']
    if profile == 'native-checkpoint-error-cut':
        markers = ['M3B:native-replayable-volume', 'M3B:native-checkpoint-failed-and-fenced',
                   'M3B-host: SIGKILL QEMU after failed checkpoint']
    if profile == 'native-checkpoint-error-recovery':
        markers = ['M3B:native-failed-window-pending', 'M3B:ublk-recovered-native-write-after-cut',
                   'M3B:write-cost-exact seeds=240 blocks=2048', 'M3B:exit=0']
    if profile == 'native-flush-error':
        markers = ['M3B:lower-flush-failed', 'M3B:fenced-after-lower-restored',
                   'M3B:ublk-reopened-native-write', 'M3B:exit=0']
    if profile in ('native-flush-trace', 'native-replay-trace'):
        markers = ['M3B:trace-begin', 'M3B:trace-end', 'M3B:write-cost-exact seeds=240 blocks=2048',
                   'M3B:native-writer-excludes-alternate-name', 'M3B:exit=0']
    if profile == 'native-replay-trace':
        markers.append('M3B:native-replayable-volume')
    if profile == 'native-indexed-corrupt':
        markers = ['M3B:ublk-seeded-indexed-volume', 'M3B:native-writer-excludes-alternate-name',
                   'M3B:native-rejected-retained-corruption-before-publication', 'M3B:exit=0']
    if profile == 'native-indexed-cut':
        markers.append('M3B:ublk-seeded-indexed-volume')
    if profile in ('ublk-recovery', 'indexed-recovery'):
        markers = ['M3B:ublk-recovered-native-write-after-cut', 'M3B:exit=0']
    if profile.startswith(('cost-', 'compare-native-')) and profile.endswith('-recovery'):
        seeds = 80 if profile.startswith('cost-small-') else 240
        markers = ['M3B:ublk-recovered-native-write-after-cut', 'M3B:exit=0',
                   f'M3B:write-cost-exact seeds={seeds} blocks=2048']
    root = None
    if profile.startswith('compare-') and profile.endswith('-checkpoint'):
        markers = ['M3B:write-cost-exact seeds=240 blocks=2048', 'M3B:exit=0']
        if opts.replayable and profile == 'compare-native-checkpoint':
            roots = [m[1] for line in lines if (m := re.fullmatch(r'M3B:clean-checkpoint-root=([a-f0-9]{64})', line))]
            if len(roots) != 1:
                raise SystemExit(f'clean checkpoint did not yield an exact root; see {console}')
            root = roots[0]
            markers = ['M3B:native-replayable-volume', 'M3B:checkpoint-nonexclusive-refused',
                       f'M3B:clean-checkpoint-root={root}', 'M3B:exit=0']
        checkpoint_sample(lines, profile == 'compare-zvol-checkpoint' or opts.replayable, console)
        pattern = r'M3B:checkpoint-lower sectors_read=\d+ sectors_written=\d+ flushes=\d+'
        if sum(re.fullmatch(pattern, line) is not None for line in lines) != 1:
            raise SystemExit(f'checkpoint did not record lower I/O exactly once; see {console}')
    if profile == 'ordinary-native-rollover-fault-cut':
        markers = ['M3B:ordinary-exact blocks=2048', 'M3B:ordinary-rollover-selector-error-fenced',
                   'M3B-host: SIGKILL QEMU after failed native write']
        if not any(f'I/O error, dev vda, sector {failed_sector} ' in line and '(WRITE)' in line for line in lines):
            raise SystemExit(f'missing lower span-selector write error; see {console}')
    if profile == 'ordinary-native-rollover-cut':
        markers = ['M3B:ordinary-write-predecessor-exported', 'M3B:ordinary-rollover-acked=4096',
                   'M3B:ordinary-rollover-live-exact', 'M3B-host: SIGKILL QEMU after block flush']
    if profile in ('ordinary-native-reuse-cut', 'ordinary-native-retained-cut', 'ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut'):
        markers = ['M3B:ordinary-reuse-acked=12288', 'M3B:ordinary-reuse-live-exact',
                   'M3B-host: SIGKILL QEMU after block flush']
    if profile == 'ordinary-native-reuse-cut' and opts.ordinary_attribution:
        markers += ['M3B:ordinary-function-profile-begin', 'M3B:ordinary-function-profile-end']
        frontiers = [int(m[1]) for line in lines if (m := re.match(r'^M3B:ordinary-window end=(\d+) ', line))]
        if frontiers != list(range(256, 12289, 256)):
            raise SystemExit(f'incomplete ordinary write attribution; see {console}')
    if profile in ('ordinary-native-retained-cut', 'ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut'):
        markers.insert(0, 'M3B:ordinary-snapshot-and-clone-created')
    if profile in ('ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut'):
        markers.remove('M3B:ordinary-reuse-acked=12288')
        acks = [int(m[1]) for line in lines if (m := re.fullmatch(r'M3B:ordinary-cycle-acked=(\d+)', line))]
        if acks != list(range(512, 12289, 512)):
            raise SystemExit(f'incomplete native reattachment sequence; see {console}')
    if profile in ('ordinary-native-mixed-cut', 'ordinary-native-mixed-cycle-cut', 'ordinary-native-mixed-changed-cut'):
        markers.insert(1, 'M3B:ordinary-mixed-filesystem-seed-exact')
    if profile == 'ordinary-native-mixed-cut' and opts.ordinary_wide_catalog:
        markers.insert(0, 'M3B:ordinary-wide-filesystem-catalog-created')
    if profile == 'ordinary-native-mixed-changed-cut':
        changed = 'M3B:ordinary-mixed-filesystem-replace-exact'
        if opts.ordinary_handoff_checkpoint:
            markers.append('M3B:ordinary-handoff-empty-unchanged')
            for marker in (changed, 'M3B:ordinary-handoff-inventory-exact'):
                if lines.count(marker) != 23:
                    raise SystemExit(f'expected 23 {marker}; see {console}')
        else:
            markers.insert(2, changed)
    if profile == 'ordinary-native-mixed-seed':
        markers = ['M3B:ordinary-snapshot-and-clone-created', 'M3B:ordinary-mixed-filesystem-seed-exact',
                   'M3B:ordinary-write-predecessor-exported', 'M3B:exit=0']
    if profile == 'ordinary-native-space-cut':
        markers = ['M3B:ordinary-write-predecessor-exported', 'M3B:ordinary-native-write-refused-live-owner',
                   'M3B:ordinary-snapshot-and-clone-created',
                   'M3B:ordinary-unscanned-volume-catalog-created',
                   'M3B:ordinary-space-refused-without-media-change',
                   'M3B-host: SIGKILL QEMU after block flush']
        if lines.count('M3B:ordinary-unfunded-no-lower-io') != 2:
            raise SystemExit(f'first refusal and retry must both leave lower writes and flushes unchanged; see {console}')
    if profile == 'ordinary-native-rollover-reopen':
        markers = ['M3B:ordinary-exact blocks=2048', 'M3B:ordinary-rollover-cold-native-exact', 'M3B:exit=0']
    if profile == 'ordinary-native-space-reopen':
        markers = ['M3B:ordinary-exact blocks=2048', f'M3B:ordinary-safe-handback-acked={ordinary_acked}',
                   'M3B:exit=0']
    if profile in ('ordinary-native-retained-reopen', 'ordinary-native-mixed-reopen', 'ordinary-native-mixed-changed-reopen'):
        markers = [f'M3B:ordinary-safe-handback-acked={ordinary_acked}', 'M3B:ordinary-retained-clone-exact',
                   'M3B:ordinary-retained-snapshot-exact', 'M3B:exit=0']
        if profile != 'ordinary-native-retained-reopen':
            markers.insert(0, 'M3B:ordinary-mixed-filesystem-reopen-exact')
        if lines.count('M3B:ordinary-exact blocks=2048') != 3:
            raise SystemExit(f'expected independent exact current, clone and snapshot reads; see {console}')
    if profile == 'ordinary-native-pins-reopen':
        markers = [f'M3B:ordinary-safe-handback-acked={ordinary_acked}', 'M3B:ordinary-retained-clone-exact',
                   'M3B:exit=0']
        if lines.count('M3B:ordinary-exact blocks=2048') != 2:
            raise SystemExit(f'expected independent exact current and clone reads; see {console}')
    if profile == 'ordinary-ext4-cut':
        markers = ['M3B:ublk-ext4-unmounted-and-detached', 'M3B:ext4-seed-files-exact',
                   'M3B:ext4-replace-files-exact', 'M3B:native-ext4-rename-synced',
                   'M3B-host: SIGKILL QEMU after ext4 file and directory fsync']
        if any(line.startswith('M3B:exit=') for line in lines):
            raise SystemExit(f'ordinary ext4 writer exited before cut; see {console}')
    if profile == 'native-ext4-cut':
        seed_marker = ('M3B:ublk-no-extra-index-seeding' if opts.without_index_seeding
                       else 'M3B:ublk-indexed-tail-beyond-inner-ext4')
        markers = [seed_marker, 'M3B:ext4-seed-files-exact', 'M3B:ublk-ext4-unmounted-and-detached']
        if opts.expect_native_flat_refusal:
            markers += ['M3B:native-refused-flat-replayable-admission', 'M3B:exit=0']
        else:
            markers += ['M3B:native-writer-excludes-alternate-name', 'M3B:native-replayable-volume']
            if opts.expect_native_shape_refusal:
                markers += ['M3B:native-ext4-refused-allocation', 'M3B:exit=0']
            else:
                markers += ['M3B:ext4-replace-files-exact', 'M3B:native-ext4-rename-synced',
                            'M3B-host: SIGKILL QEMU after ext4 file and directory fsync']
    if profile in ('native-height-cut', 'native-height-mixed-cut'):
        if lines.count('M3B:height-grown-exact blocks=2048') != 2:
            raise SystemExit(f'height growth not verified before and after native reattach; see {console}')
        markers = ['M3B:height-exact rows=80 blocks=2048', 'M3B:native-replayable-volume',
                   'M3B:height-final-exact blocks=2048', 'M3B:native-height-final-flush-acked',
                   'M3B-host: SIGKILL QEMU after block flush']
    if profile in ('native-height-recovery', 'native-height-mixed-recovery'):
        markers = ['M3B:height-final-exact blocks=2048', 'M3B:exit=0']
    if profile in PENDING_HEIGHT_CUTS:
        roots = [m[1] for line in lines if (m := re.fullmatch(r'M3B:height-before-growth-root=([a-f0-9]{64})', line))]
        if len(roots) != 1:
            raise SystemExit(f'height growth did not report the seed root; see {console}')
        root = roots[0]
        markers = ['M3B:height-exact rows=80 blocks=2048', 'M3B:native-replayable-volume',
                   f'M3B:height-before-growth-root={root}', 'M3B:native-height-first-flush-acked',
                   'M3B-host: SIGKILL QEMU after block flush']
    if recut:
        markers = ['M3B:height-intent-was-pending', ack.decode(), event.decode()]
        if any('serving /dev/ublkb' in line or line == 'M3B:exit=0' for line in lines):
            raise SystemExit(f'ublk became available before the recovery cut; see {console}')
    if profile in PENDING_HEIGHT_REOPENS:
        roots = [m[1] for line in lines if (m := re.fullmatch(r'M3B:height-replayed-root=([a-f0-9]{64})', line))]
        if len(roots) != 1 or roots[0] == expected_root or lines.count('M3B:height-grown-exact blocks=2048') != 2:
            raise SystemExit(f'height replay did not reopen the exact successor through both carriers; see {console}')
        boundary = (f'M3B:height-recovered-generation={seed_generation + 1}' if opts.height_recut == 'after'
                    else 'M3B:height-intent-was-pending')
        markers = [boundary, f'M3B:height-replayed-root={roots[0]}', 'M3B:exit=0']
        if opts.height_recut == 'before':
            markers.append(f'M3B:height-recovered-generation={seed_generation + 1}')
    if profile == 'native-height-refusal':
        if lines.count('M3B:height-exact rows=80 blocks=2048') != 3:
            raise SystemExit(f'height refusal did not preserve all blocks across carriers; see {console}')
        markers = ['M3B:native-replayable-volume', 'M3B:native-height-pwrite-refused block=1008',
                   'M3B:height-original-root-reopened', 'M3B:exit=0']
    if profile == 'native-zero-cut':
        markers = ['M3B:native-replayable-volume', 'M3B:native-writer-excludes-alternate-name']
        if opts.expect_native_zero_refusal:
            markers += ['M3B:native-zero-pwrite-refused', 'M3B:exit=0']
        else:
            markers += ['M3B:zero-exact writes=80 blocks=2048', 'M3B:zero-exact writes=10 blocks=2048',
                        'M3B:zero-exact writes=9 blocks=2048', 'M3B:native-zero-final-flush-acked',
                        'M3B-host: SIGKILL QEMU after block flush']
    if profile == 'native-zero-recovery':
        markers = ['M3B:zero-exact writes=9 blocks=2048', 'M3B:exit=0']
    if profile == 'native-flat-promotion-cut':
        markers = ['M3B:native-replayable-volume', 'M3B:promotion-exact rows=80 blocks=2048',
                   'M3B:promotion-exact rows=81 blocks=2048', 'M3B:native-promotion-final-flush-acked',
                   'M3B-host: SIGKILL QEMU after block flush']
    if profile == 'native-flat-promotion-recovery':
        markers = ['M3B:promotion-exact rows=81 blocks=2048', 'M3B:exit=0']
    if profile.startswith('ordinary-ublk-ext4-reuse-'):
        boundary = {
            'seed': ['M3B:ext4-seed-files-exact', 'M3B:exit=0'],
            'cut': ['M3B:ext4-reuse-live-exact writes=4096', 'M3B:ext4-reuse-cut-ready',
                    'M3B-host: SIGKILL QEMU after ext4 file and directory fsync'],
            'recover': ['M3B:ext4-reuse-cold-exact writes=4096', 'M3B:ext4-fsck-clean', 'M3B:exit=0'],
            'retained': ['M3B:ext4-verify-seed-files-exact', 'M3B:ext4-fsck-clean', 'M3B:exit=0'],
        }
        markers = boundary[profile.rsplit('-', 1)[1]]
        if opts.ordinary_ext4_mounted:
            markers += ['M3B:ext4-mounted-fuse-guard-exact']
    if profile in ('native-ext4-recovery', 'ordinary-ext4-recovery'):
        markers = ['M3B:ext4-journaled-volume-remounted', 'M3B:ext4-fsck-clean',
                   'M3B:ext4-verify-files-exact', 'M3B:exit=0']
    if profile == 'compare-native-clean-reopen':
        markers = [f'M3B:cold-clean-native={expected_root}',
                   'M3B:write-cost-exact seeds=240 blocks=2048', 'M3B:exit=0']
    if profile == 'compare-zvol-clean-reopen':
        markers = ['M3B:cold-clean-zvol', 'M3B:write-cost-exact seeds=240 blocks=2048', 'M3B:exit=0']
    if opts.replayable and profile == 'compare-native-cut':
        markers.append('M3B:native-replayable-volume')
    if profile == 'compare-zvol-cut':
        markers = ['M3B:zvol-write-flush-acked', 'M3B-host: SIGKILL QEMU after block flush']
    if profile == 'steady-zvol-cut':
        markers = ['M3B:ordinary-reuse-acked=12288', 'M3B:ordinary-exact blocks=2048',
                   'M3B:steady-zvol-live-exact', 'M3B-host: SIGKILL QEMU after block flush']
    if profile == 'steady-zvol-recovery':
        markers = ['M3B:ordinary-exact blocks=2048', 'M3B:steady-zvol-recovered-after-cut', 'M3B:exit=0']
    if profile == 'compare-zvol-recovery':
        markers = ['M3B:zvol-recovered-after-cut', 'M3B:write-cost-exact seeds=240 blocks=2048', 'M3B:exit=0']
    if profile == 'indexed':
        markers.append('M3B:reachable-indexed-data-corruption-refused')
    if profile in ('native-flush-trace', 'native-replay-trace') or (
            profile.startswith('compare-') and profile.endswith(('-cut', '-checkpoint'))):
        markers.append('M3B:write-submit=' + ('aio-dsync' if opts.aio_dsync else 'pwrite-dsync'))
    if profile in ('native-flush-error', 'native-checkpoint-error-cut'):
        markers.append('M3B:dm-flakey=' + ('builtin' if opts.dm_flakey == 'builtin' else 'module'))
    markers.append('M3B:ublk-driver=' + ('module' if opts.ublk is not None else 'builtin'))
    if (any(lines.count(m) != 1 for m in markers) or
            any(any(bad in line for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'BUG at', 'Oops:', 'rcu: stall'))
                for line in lines)):
        raise SystemExit(f'native handoff did not pass; see {console}')
    if profile in ('native-flush-trace', 'native-replay-trace'):
        attribute_trace(lines, console, profile == 'native-replay-trace', opts.aio_dsync)
    print(f'{profile}: fixture boot through stop: {time.monotonic() - start:.3f}s')
    for line in lines:
        if line.startswith('M3B:') or line.startswith('M3B-host:'):
            print(line)
    with (dst / f'{log_name}.sha256.txt').open('x') as out:
        inputs = [opts.cli, opts.kernel, opts.module, console]
        if opts.ublk is not None:
            inputs.append(opts.ublk)
        if opts.compare_zvol or opts.compare_ordinary_zvol or opts.compare_ordinary_read_zvol:
            inputs.extend((opts.spl, opts.zfs, opts.zfs_userspace / 'sbin/zpool', opts.zfs_userspace / 'sbin/zfs'))
        if profile in ('native-flush-error', 'native-checkpoint-error-cut'):
            inputs.append(opts.dmsetup)
            if opts.dm_flakey != 'builtin':
                inputs.append(opts.dm_flakey)
        if opts.height_recut:
            inputs.extend((HERE / 'height-recut.c', opts.boot_image))
        if blkdebug is not None:
            inputs.append(blkdebug)
        if profile.startswith('ordinary-'):
            inputs.extend((HERE / 'init', HERE / 'indexed-cost.c', opts.boot_image))
        if profile in (*EXT4_CUTS, 'native-ext4-recovery', 'ordinary-ext4-recovery') or profile.startswith('ordinary-ublk-ext4-reuse-'):
            inputs.extend((*opts.ext4_tools, HERE / 'ext4-files.c', opts.boot_image))
        for image in inputs:
            with image.open('rb') as src:
                print(hashlib.file_digest(src, 'sha256').hexdigest(), image, file=out)

    return root


def attribute_trace(lines, console, replayable, aio):
    start = lines.index('M3B:trace-begin')
    end = lines.index('M3B:trace-end')
    trace = lines[start + 1:end]
    text = '\n'.join(trace)
    headers = re.findall(r'entries-in-buffer/entries-written: (\d+)/(\d+)', text)
    devices = [line for line in lines if line.startswith('M3B:trace-devices ')]
    match = re.fullmatch(r'M3B:trace-devices backing=(\d+:\d+) export=(\d+:\d+)', devices[0]) if len(devices) == 1 else None
    if len(headers) != 1 or headers[0][0] != headers[0][1] or not match:
        raise SystemExit(f'incomplete native attribution trace; see {console}')
    where = []
    for mark in ('tidefs-timed-writes', 'tidefs-final-fdatasync', 'tidefs-ack'):
        marker = [i for i, line in enumerate(trace) if line.endswith(f'tracing_mark_write: {mark}')]
        if len(marker) != 1:
            raise SystemExit(f'missing or duplicate {mark} marker; see {console}')
        where.append(marker[0])
    if where != sorted(where):
        raise SystemExit(f'out-of-order trace markers; see {console}')
    backing, export = (dev.replace(':', ',') for dev in match.groups())
    total = 0
    publication = ('Pair', 'seal') if replayable else ('write_sector', 'confirm')
    roles = (*publication, 'tidefs_rw_operate')
    writes = (48, 1, 0 if aio else 48) if replayable else (48, 96, 48)
    for phase, lo, hi, expected in (('writes', *where[:2], writes),
                                    ('final-fdatasync', *where[1:], (0, 0, 1))):
        counts = Counter()
        by_role = {role: Counter() for role in roles}
        caller_role = None
        for line in trace[lo + 1:hi]:
            if 'tidefs_rw_sync <-' in line:
                # Rust mangling varies, but these exact function names are retained.
                caller = line.rsplit(' <-', 1)[-1]
                caller_role = next((name for name in roles if name in caller), None)
                if caller_role is None:
                    raise SystemExit(f'unknown native barrier caller: {caller}')
                counts[caller_role] += 1
            elif 'ext4_sync_file <-' in line:
                counts['ext4'] += 1
            elif 'jbd2_journal_commit_transaction <-' in line:
                counts['journal'] += 1
                if caller_role:
                    by_role[caller_role]['journal'] += 1
            elif f'block_rq_issue: {backing} FF ' in line:
                counts['backing'] += 1
                if caller_role:
                    by_role[caller_role]['backing'] += 1
            elif f'block_rq_issue: {export} FF ' in line:
                counts['export'] += 1
            elif f'block_rq_issue: {export} WF' in line:
                counts['fua'] += 1
        if counts['fua'] != (48 if phase == 'writes' else 0):
            raise SystemExit(f'unexpected {phase} native FUA request count {counts}; see {console}')
        if (tuple(counts[name] for name in roles) != expected
                or counts['ext4'] != sum(expected) or counts['export'] != expected[2]):
            raise SystemExit(f'unexpected {phase} native sync counts {counts}; see {console}')
        total += counts['backing']
        detail = ', '.join(f'{name}={counts[name]}' for name in roles)
        print(f'{phase}: {detail}, ext4={counts["ext4"]}, journal={counts["journal"]}, '
              f'export-fua={counts["fua"]}, backing-flushes={counts["backing"]}')
        if replayable:
            # This workload has one synchronous submitter and an ordered worker.
            # A request outside a barrier interval could still be ext4 background
            # activity. This grouping is by event order, not a Linux causality proof.
            for name in roles:
                print(f'{phase}: after {name} journal={by_role[name]["journal"]} '
                      f'backing-flushes={by_role[name]["backing"]}')
    lower = [line for line in lines if line.startswith('M3B:write-cost-lower ')]
    if len(lower) != 1 or not lower[0].endswith(f' flushes={total}'):
        raise SystemExit(f'backing request trace did not reconcile with diskstat; see {console}')


def ordinary_read_damage(argv, console, disk, range_test=False):
    # The seed writes this exact 16 KiB body in one request, then replaces
    # its second block. Damage the fourth block while requesting the first.
    values = range(17, 33) if range_test else range(0x41, 0x45)
    needle = b''.join(bytes([value]) * 4096 for value in values)
    seed = disk.read_bytes()
    at = seed.find(needle)
    if (at < 96 or seed.find(needle, at + 1) != -1 or seed[at - 96:at - 88] != b'VLOSREC1'
            or struct.unpack_from('<Q', seed, at - 72)[0] != len(needle)
            or seed[at + len(needle) + 16:at + len(needle) + 24] != b'VLOSINT4'):
        raise SystemExit('expected one intact multi-block seed record')
    points = {'body': at + len(needle) - 4096}
    if not range_test:
        points['trailer'] = at + len(needle) + 16 + 48
    mutate_during_read(argv, console, disk, points)


def mutate_during_read(argv, console, disk, points):
    with disk.open('rb', buffering=0) as raw:
        initial = {part: os.pread(raw.fileno(), 1, offset) for part, offset in points.items()}
    if any(len(value) != 1 for value in initial.values()):
        raise SystemExit('short read of fixture mutation point')
    responses = {f'M3B:ordinary-read-{verb}-{part}'.encode(): (offset, value, reply)
                 for part, offset in points.items()
                 for verb, value, reply in [('ready', initial[part][0] ^ 0x80, b'damaged\n'),
                                            ('checked', initial[part][0], b'restored\n')]}
    with disk.open('r+b', buffering=0) as raw, console.open('xb') as log, selectors.DefaultSelector() as poll, \
            sp.Popen(argv, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.STDOUT) as vm:
        poll.register(vm.stdout, selectors.EVENT_READ)
        deadline, pending = time.monotonic() + 100, b''
        try:
            while (remaining := deadline - time.monotonic()) > 0 and poll.select(remaining):
                chunk = os.read(vm.stdout.fileno(), 65536)
                if not chunk:
                    if vm.wait(timeout=5) == 0 and not responses:
                        return
                    break
                log.write(chunk)
                *lines, pending = (pending + chunk).split(b'\n')
                for line in lines:
                    match = responses.pop(line.rstrip(b'\r'), None)
                    if match is not None:
                        offset, value, reply = match
                        if os.pwrite(raw.fileno(), bytes([value]), offset) != 1:
                            raise SystemExit('short fixture mutation')
                        os.fdatasync(raw.fileno())
                        vm.stdin.write(reply)
                        vm.stdin.flush()
            raise SystemExit(f'incomplete live ordinary read damage test; see {console}')
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait(timeout=5)
            for part, offset in points.items():
                if os.pwrite(raw.fileno(), initial[part], offset) != 1:
                    raise SystemExit('short fixture restoration')
            os.fdatasync(raw.fileno())


def cut_at_ack(argv, console, marker, checkpoint_error=False, event_label=None):
    with sp.Popen(argv, stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.STDOUT) as vm, \
            console.open('xb') as log, selectors.DefaultSelector() as poll:
        poll.register(vm.stdout, selectors.EVENT_READ)
        deadline = time.monotonic() + 100
        pending = b''
        try:
            while (remaining := deadline - time.monotonic()) > 0 and poll.select(remaining):
                chunk = os.read(vm.stdout.fileno(), 65536)
                if not chunk:
                    break
                log.write(chunk)
                *lines, pending = (pending + chunk).split(b'\n')
                if marker in [line.rstrip(b'\r') for line in lines]:
                    vm.kill()
                    if vm.wait(timeout=5) != -signal.SIGKILL:
                        break
                    event = b'M3B-host: SIGKILL QEMU after ' + (b'failed checkpoint' if checkpoint_error else b'block flush')
                    log.write((event_label or event) + b'\n')
                    return
            raise SystemExit(f'no expected guest marker before whole-VM cut; see {console}')
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait(timeout=5)


if __name__ == '__main__':
    main()
