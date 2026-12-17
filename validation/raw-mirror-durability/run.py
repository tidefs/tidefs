#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise two ordered direct-write stages on disposable nested-QEMU disks."""

import argparse
import base64
from collections import Counter
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import statistics
import subprocess as sp

HERE = Path(__file__).resolve().parent
FIXTURE = HERE.parent
MODULES = ('hkdf', 'nvme-auth', 'nvme-keyring', 'nvme-core', 'nvme')
KERNEL = '7.0.0-44-generic'
KERNEL_SHA = 'b9bf9d1463a63a53512e473f3589e66097eb6d40981d6059af231b6ef251a3b9'


def require(ok, text):
    if not ok:
        raise RuntimeError(text)


def digest(path):
    with open(path, 'rb') as src:
        return hashlib.file_digest(src, 'sha256').hexdigest()


def build(boot, kernel, busybox, out):
    root = out / 'root'
    for sub in ('bin', 'dev', 'proc', 'sys', 'mods'):
        (root / sub).mkdir(parents=True, exist_ok=True)
    files = [HERE / p for p in ('init', 'run.py', 'stages.c')]
    tools = [Path(shutil.which(p)).resolve() for p in ('cc', 'cpio', 'gzip', 'qemu-system-x86_64', 'strace', 'zstd')]
    shutil.copyfile(HERE / 'init', root / 'init')
    (root / 'init').chmod(0o755)
    shutil.copy2(busybox, root / 'bin/busybox')
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            str(HERE / 'stages.c'), '-o', str(root / 'bin/stages')], check=True, timeout=30)
    dependencies = sp.check_output(['modprobe', '--show-depends', '--set-version', KERNEL, 'nvme'], text=True)
    mods = []
    for row in dependencies.splitlines():
        verb, module = row.split()
        require(verb == 'insmod', 'unexpected NVMe dependency')
        compressed = Path(module)
        require(compressed.suffix == '.zst', 'unexpected module compression')
        mods.append(compressed)
        sp.run(['zstd', '-qd', str(compressed), '-o', str(root / 'mods' / compressed.stem)], check=True)
    require(tuple(p.name.split('.')[0] for p in mods) == MODULES, 'unexpected order of NVMe dependencies')
    archive = out / 'boot.cpio'
    listing = b'\0'.join(str(p.relative_to(root)).encode() for p in sorted(root.rglob('*'))) + b'\0'
    with archive.open('xb') as raw:
        sp.run(['cpio', '--quiet', '-o', '-0', '-H', 'newc'], cwd=root, input=listing, stdout=raw, check=True)
    with boot.open('xb') as image:
        sp.run(['gzip', '-n', '-c', '-1', archive], stdout=image, check=True)
    names = (*files, *mods, *tools, kernel, busybox, boot, root / 'bin/stages',
             FIXTURE / 'power-cut/run.py', FIXTURE / 'sustained-mirror-zvol/member-trace.py')
    (out / 'inputs.txt').write_text(''.join(f'{digest(path)}  {path}\n' for path in names))
    archive.unlink()
    shutil.rmtree(root)


def trace_summary(rows, transport, count, parser):
    devices = tuple((n.replace(':', ','), int(fua)) for row in rows
                    if row.startswith('M2:raw-stage-device ')
                    for _, _, n, fua in [row.split()])
    require(len({name for name, _ in devices}) == 2, 'missing distinct guest members')
    require(all(fua == int(transport == 'nvme') for _, fua in devices), 'unexpected FUA capability')
    first = rows.index('M2:raw-stage-trace-begin')
    clock_notice = r'\[ *[0-9.]+\] clocksource: Long readout interval, skipping watchdog check: cs_nsec: \d+ wd_nsec: \d+'
    (end,) = (i for i, row in enumerate(rows) if re.fullmatch(
        'M2:raw-stage-trace-end(?:' + clock_notice + ')?', row))
    require(first + 3 <= end, 'wrong trace marker order')
    checksum = re.fullmatch(r'([a-f0-9]{64})  /stages.trace', rows[first + 1])
    require(checksum, 'missing trace checksum')
    # Keep the raw console, including the clocksource notice. Only the
    # exact known printk pattern can be removed from the encoded bytes.
    payload = ''.join(re.sub(clock_notice, '', row) for row in rows[first + 2:end])
    trace = gzip.decompress(base64.b64decode(payload, validate=True))
    require(hashlib.sha256(trace).hexdigest() == checksum[1], 'serial trace bytes changed')
    rows = trace.decode('ascii').splitlines()
    loss = Counter()
    for row in rows:
        if m := parser['LOSS'].fullmatch(row):
            key, value = m.groups()
            require(int(value) == 0, 'trace lost events')
            loss[key] += 1
    require(loss == {'overrun': 2, 'commit overrun': 2, 'dropped events': 2}, 'missing trace stats')
    (header,) = (m for row in rows if (m := parser['BUFFER'].fullmatch(row)))
    retained, written = map(int, header.groups())
    require(retained == written > 0, 'incomplete trace')
    observed = {device: Counter() for device, _ in devices}
    locations = {device: Counter() for device, _ in devices}
    expected = Counter((2048 + i * 256 + offset, sectors) for i in range(count)
                       for offset, sectors in ((0, 16), (32, 8), (64, 8), (96, 8)))
    pending = Counter()
    data_completed = set()
    postflush_completed = set()
    matched = 0
    command_pattern = re.compile(r'\bnvme_setup_cmd: nvme(\d+): .*?cmd=\(nvme_cmd_write '
                                 r'slba=(\d+), len=(\d+), ctrl=0x([0-9a-f]+), ')
    commands = {}
    commands_fua = Counter()
    for row in rows:
        if 'nvme_setup_cmd:' in row:
            matched += 1
            if m := command_pattern.search(row):
                ctrl, slba, length, flags = m.groups()
                commands.setdefault(ctrl, Counter())[int(slba), int(length) + 1] += 1
                if int(flags, 16) & 0x4000:
                    commands_fua[ctrl] += 1

        if 'block_rq_' not in row:
            continue
        line = parser['LINE'].fullmatch(row)
        event = parser['BLOCK'].fullmatch(line.group(4)) if line else None
        require(event, f'unrecognized block event: {row}')
        phase, device, operation, sector, sectors, status = event.groups()
        matched += 1
        if device not in observed:
            continue
        sector, sectors = int(sector), int(sectors)
        if phase == 'complete':
            require(status == '0', 'member request error')
        if operation == 'FF' and sectors == 0:
            category, sector = 'flush', 0
        elif phase == 'complete' and operation == 'WS' and sectors == 0:
            # Linux completes the flush sequence separately from the data
            # request. With emulated FUA it retains the data request's LBA.
            if sector:
                key = (device, sector)
                require(transport == 'virtio' and key in data_completed and key not in postflush_completed,
                        f'unexpected completion of a postflush sequence: {row}')
                postflush_completed.add(key)
                observed[device]['postflush-sequences'] += 1
            continue  # no device issue, no completed data bytes
        else:
            require('W' in operation and sectors > 0, f'unexpected member I/O: {row}')
            category = 'write'
        key = (device, category, sector, sectors)
        if phase == 'issue':
            pending[key] += 1
            observed[device][category] += 1
            if category == 'write':
                observed[device]['sectors'] += sectors
                observed[device][f'write-{operation}'] += 1
                locations[device][sector, sectors] += 1
        else:
            require(pending[key] > 0, f'unmatched completion: {row}')
            pending[key] -= 1
            if category == 'write':
                data_completed.add((device, sector))
    require(matched == retained and not any(pending.values()), 'not every traced request matched')
    require(all(x['write'] == 4 * count and x['sectors'] == 40 * count for x in observed.values()),
            'unexpected raw write shape')
    require(all(found == expected for found in locations.values()), 'unexpected written address or length')
    if transport == 'nvme':
        require(len(commands) == 2 and all(ranges == expected for ranges in commands.values()),
                'not every write was seen in the NVMe command trace')
    else:
        require(not commands, 'unexpected NVMe trace on virtio')
    return observed, {ctrl: commands_fua[ctrl] for ctrl in commands}


def backend_summary(path, count):
    # QEMU v8.2.2 block/trace-events, BDRV_REQ_FUA in include/block/block-common.h.
    pattern = re.compile(r'\bblk_co_pwritev blk (0x[0-9a-f]+) bs 0x[0-9a-f]+ '
                         r'offset (\d+) bytes (\d+) flags 0x([0-9a-f]+)$')
    writes = Counter()
    ranges = {}
    flush = 0
    for row in path.read_text().splitlines():
        if 'pci_nvme_flush_ns' in row:
            flush += 1
        elif 'blk_co_pwritev' in row:
            match = pattern.search(row)
            require(match, f'unrecognized backend event: {row}')
            member, offset, length, flags = match.groups()
            writes[flags] += 1
            ranges.setdefault(member, Counter())[int(offset), int(length)] += 1
    expected = Counter((1048576 + i * 131072 + offset, size) for i in range(count)
                       for offset, size in ((0, 8192), (16384, 4096), (32768, 4096), (49152, 4096)))
    require(len(ranges) == 2 and all(found == expected for found in ranges.values()),
            'backend trace missing or unexpected writes')
    return dict(write_flags=dict(writes), fua_writes=sum(n for f, n in writes.items() if int(f, 16) & 0x10),
                nvme_flush_commands=flush)


def backing_syncs(prefix, media):
    per_member = {p.name: 0 for p in media}
    files = sorted(prefix.parent.glob(prefix.name + '.*'))
    require(files, 'missing backing syscall trace')
    killed = set()
    signal_senders = set()
    for path in files:
        for row in path.read_text().splitlines():
            if row == '+++ killed by SIGKILL +++':
                killed.add(path.suffix[1:])
            elif sig := re.fullmatch(r'--- SIGUSR1 \{si_signo=SIGUSR1, si_code=SI_TKILL, si_pid=(\d+), si_uid=\d+\} ---', row):
                signal_senders.add(sig[1])
            elif row == '+++ exited with 0 +++':
                continue
            elif m := re.fullmatch(r'(?:fdatasync|fsync)\(\d+<([^>]+)>\) += 0', row):
                name = Path(m.group(1)).name
                require(name in per_member, f'unexpected sync target: {row}')
                per_member[name] += 1
            else:
                raise RuntimeError(f'unexpected or incomplete backing sync: {row}')
    require(killed and len(signal_senders) <= 1 and signal_senders <= killed,
            'backing trace did not bind the cut and QEMU thread signals')
    return per_member


def measure(kernel, boot, out, transport, mode, count, run_guest, parser):
    out.mkdir()
    media = [out / f'{member}.raw' for member in 'ab']
    for path in media:
        with path.open('xb') as image:
            os.posix_fallocate(image.fileno(), 0, 32 << 20)
    common = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2',
              '-m', '768M', '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
              '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', str(kernel),
              '-initrd', str(boot)]
    for member, path in zip('ab', media, strict=True):
        dev = 'nvme' if transport == 'nvme' else 'virtio-blk-pci'
        cache = ',write-cache=on' if transport == 'nvme' else ''
        common += ['-drive', f'if=none,id={member},format=raw,file={path},cache=none',
                   '-device', f'{dev},drive={member},serial=tidefs-fua-{member}{cache}']
    (out / 'argv.json').write_text(json.dumps(common) + '\n')
    args = lambda action: common + ['-append', f'console=ttyS0 panic=-1 {transport} {action} {count}']
    write_args = args(mode)
    if mode.endswith('-trace') and transport == 'nvme':
        events = out / 'events.txt'
        events.write_text('blk_co_pwritev\npci_nvme_flush_ns\n')
        write_args += ['-trace', f'events={events},file={out / "backend.trace"}']
        # exec keeps the direct QEMU PID as the process that run_guest kills.
        write_args = ['strace', '-D', '-ff', '-y', '-e', 'trace=fsync,fdatasync',
                      '-o', str(out / 'backing-sync.trace')] + write_args
    seen = run_guest(write_args, out, 'write', 180, cut_when=('M2:raw-stage-cut-ready',),
                     expect=('M2:raw-stage-times ',))
    cold = f'M2:raw-stage-cold-exact {8 * min(64, count)}'
    reopened = run_guest(args('verify'), out, 'cold', 90, expect=(cold,))
    require(reopened.count(cold) == 1, 'wrong number of verified cold ranges')
    (sample,) = (row.split()[1:] for row in seen if row.startswith('M2:raw-stage-times '))
    n, wall, covered, p95 = map(int, sample)
    require(n == count and 0 < p95 <= covered <= wall, 'bad stage clocks')
    result = dict(transport=transport, mode=mode, count=count, exact_ranges=8 * min(64, count),
                  mean_stage_us=covered / count / 1000, p95_stage_us=p95 / 1000,
                  mean_whole_us=wall / count / 1000)
    if mode.endswith('-trace'):
        result['member_requests'], result['command_fua'] = trace_summary(seen, transport, count, parser)
        if transport == 'nvme':
            result['backend_requests'] = backend_summary(out / 'backend.trace', count)
            result['backing_syncs'] = backing_syncs(out / 'backing-sync.trace', media)
    (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result), flush=True)
    for path in media:
        path.unlink()
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('kernel', type=Path)
    p.add_argument('busybox', type=Path)
    p.add_argument('output', type=Path)
    p.add_argument('--profile', choices=('trace', 'timing'), default='trace')
    p.add_argument('--checked-trace', type=Path, help='trace output from the same setup')
    args = p.parse_args()
    require(digest(args.kernel) == KERNEL_SHA, 'not the pinned stock kernel')
    if args.profile == 'timing':
        require(args.checked_trace is not None, 'timing requires checked guest and backend traces')
        pth = args.checked_trace / 'nvme-scoped-1/result.json'
        check = json.loads(pth.read_text())
        reference = json.loads((args.checked_trace / 'nvme-sync-1/result.json').read_text())
        require(check['transport'] == 'nvme' and check['mode'] == 'scoped-trace'
                and sorted(check['command_fua'].values()) == [4 * check['count']] * 2
                and check['backend_requests']['fua_writes'] == 8 * check['count']
                and check['backend_requests']['nvme_flush_commands'] == 0
                and all(v > 0 for v in reference['backing_syncs'].values())
                and all(v == 0 for v in check['backing_syncs'].values())
                and all(not n.get('flush', 0) for n in check['member_requests'].values()),
                'NVMe backend did not preserve scoped durability; do not time this comparison')
        captured = (args.checked_trace / 'inputs.txt').read_text().splitlines()
        files = [HERE / p for p in ('init', 'run.py', 'stages.c')]
        tools = [Path(shutil.which(p)).resolve() for p in ('cc', 'qemu-system-x86_64')]
        for path in (*files, *tools, args.kernel.resolve(), args.busybox.resolve()):
            require(f'{digest(path)}  {path}' in captured, 'timing does not use the traced input')
    out = args.output.resolve()
    out.mkdir()
    boot = out / 'boot.cpio.gz'
    build(boot, args.kernel.resolve(), args.busybox.resolve(), out)
    run_guest = runpy.run_path(str(FIXTURE / 'power-cut/run.py'))['run_guest']
    parser = runpy.run_path(str(FIXTURE / 'sustained-mirror-zvol/member-trace.py'))
    count, pairs = (32, 1) if args.profile == 'trace' else (12288, 3)
    for transport in ('virtio', 'nvme'):
        all_results = {'sync': [], 'scoped': []}
        for trial in range(1, pairs + 1):
            order = ('sync', 'scoped') if trial % 2 else ('scoped', 'sync')
            for method in order:
                mode = f'{method}-trace' if count == 32 else method
                result = measure(args.kernel, boot, out / f'{transport}-{method}-{trial}', transport,
                                 mode, count, run_guest, parser)
                all_results[method].append(result)
        if args.profile == 'timing':
            keys = ('mean_stage_us', 'p95_stage_us', 'mean_whole_us')
            for method, samples in all_results.items():
                median = {key: statistics.median(row[key] for row in samples) for key in keys}
                deviation = {key: max(abs(row[key] / median[key] - 1) for row in samples) for key in keys}
                print(json.dumps(dict(transport=transport, method=method, median=median, deviation=deviation)),
                      flush=True)


if __name__ == '__main__':
    main()
