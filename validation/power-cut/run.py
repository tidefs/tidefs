#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Cut a disposable Linux VM after consumer acknowledgements and during takeover."""
import argparse
import errno
import hashlib
import mmap
import os
import re
from pathlib import Path
import selectors
import shutil
import signal
import struct
import subprocess as sp
import tempfile
import time
import uuid

RAW_CHOICE_BYTES = 216


def elf_runtime_paths(cli):
    # The kernel uses the interpreter in PT_INTERP, not the default loader
    # chosen by the host's ldd. Nix outputs encode an absolute store path.
    env = {key: value for key, value in os.environ.items() if not key.startswith('LD_')}
    env['LC_ALL'] = 'C'
    headers = sp.check_output(['readelf', '-lW', cli], text=True, env=env)
    prefix = '[Requesting program interpreter: '
    candidates = [line.strip().removeprefix(prefix).removesuffix(']')
                  for line in headers.splitlines() if line.strip().startswith(prefix)]
    if not candidates and not any(line.split()[:1] == ['INTERP'] for line in headers.splitlines()):
        return []
    if len(candidates) != 1 or not Path(candidates[0]).is_absolute():
        raise RuntimeError('invalid executable interpreter')
    loader = Path(candidates[0])
    paths = {loader}
    listing = sp.check_output([loader, '--list', cli], text=True, env=env)
    for line in listing.splitlines():
        if 'not found' in line:
            raise RuntimeError(line)
        resolved = line.rsplit('=>', 1)[-1].strip().rsplit(' (', 1)[0]
        if resolved.startswith('/'):
            paths.add(Path(resolved))
    return sorted(paths)


def mixed_guest(opts):
    return (opts.mixed_mirror or opts.mirror_grant_cut or opts.ordinary_ublk_prefix or opts.mixed_export
            or opts.mixed_pressure or opts.mixed_resize_pressure or opts.mixed_hold_pressure
            or opts.mixed_drain or opts.mixed_shutdown or opts.secondary_close
            or opts.joined_root_close or opts.underwidth_root_close
            or opts.clean_ublk_flush or opts.owner_handoff
            or opts.volume_fragment_reads or opts.mixed_loss or opts.mixed_loss_to_ublk or opts.mixed_sustained
            or opts.mixed_release_cursor or opts.mixed_release_reuse)


MIRROR_CEILING_MODES = ('mirror-ceiling', 'mirror-ceiling-readonly', 'mirror-ceiling-readonly-refusal',
                        'mirror-ceiling-mounted')


def stage(opts, dst):
    def run(*cmd, **kwargs):
        sp.run(cmd, check=True, **kwargs)

    here = Path(__file__).resolve().parent
    with tempfile.TemporaryDirectory(prefix='initrd-', dir=dst) as tmp:
        out = Path(tmp)
        for name in ('bin', 'dev', 'proc', 'sys', 'work', 'mnt', 'etc'):
            (out / name).mkdir()
        files = [(opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'),
                 (here / 'init', 'init')]
        if opts.ordinary_native_checkpoint:
            files.append((opts.ordinary_native_checkpoint, 'block.ko'))
        if opts.external_boot:
            (out / 'external-boot').touch()
        if opts.ordinary_ublk_queue_loss:
            files.append((here / 'queue-loss', 'queue-loss'))
            (out / 'test-key').write_text(os.urandom(32).hex())
            (out / 'guard').write_bytes(b'tidefs mounted FUSE guard\n')
            with (out / 'volume-image').open('wb') as volume:
                volume.write(bytes(i % 251 for i in range(4096)))
                volume.truncate(8 << 20)
            injector = 'queue-loss'
            run('cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                here / 'queue-loss-descriptor.c', '-o', out / 'bin/queue-loss-descriptor')
        elif mixed_guest(opts):
            if opts.ordinary_ublk_prefix:
                (out / 'ordinary-ublk-prefix').touch()
            if not (opts.mixed_mirror or opts.mirror_grant_cut or opts.mixed_pressure_mirror or opts.mixed_sustained_mirror
                    or opts.underwidth_root_close or opts.mixed_release_mirror):
                (out / 'mixed-single-prefix').touch()
            files.append((here / 'mixed-mirror', 'mixed-mirror'))
            if opts.mixed_release_cursor or opts.mixed_release_reuse or opts.mixed_sustained_pinned:
                files.append((here / 'release-cursor', 'release-cursor'))
            if opts.mixed_sustained_pinned:
                (out / 'sustained-pinned').touch()
            if opts.mixed_resize_pressure or opts.mixed_hold_pressure in ('catalog', 'property', 'destroy', 'volume-destroy', 'create', 'snapshot', 'volume', 'clone', 'resize', 'filesystem-snapshot'):
                files.append((here / 'catalog-pressure', 'catalog-pressure'))
            if opts.mixed_rename_sync_first:
                (out / 'mixed-rename-sync-first').write_text(opts.mixed_rename_sync_first)
            (out / 'test-key').write_text(os.urandom(32).hex())
            if opts.mixed_receipt:
                (out / 'mixed-receipt').write_text(opts.mixed_receipt)
            if opts.mixed_receipt_witness:
                (out / 'mixed-receipt-witness').touch()
            if opts.require_mirror_batch:
                (out / 'require-mirror-batch').touch()
            if opts.mixed_sustained_reclaim_page_cut:
                for name in ('require-mirror-batch', 'arm', 'cut-reclaim-page-one-member'):
                    (out / name).touch()
            if opts.mirror_prepare_workers is not None:
                (out / 'mirror-prepare-workers').write_text(str(opts.mirror_prepare_workers) + '\n')
            if opts.mixed_erasure:
                (out / 'mixed-erasure').write_text(opts.mixed_erasure)
            if opts.clean_ublk_flush:
                symbols = sp.check_output(['nm', '-S', '--demangle', opts.cli], text=True)
                spans = re.findall(r'^([0-9a-f]+) ([0-9a-f]+) [tT] tidefs_pool_runtime::PoolVolume::flush_inner$',
                                   symbols, re.M)
                if len(spans) != 1 or not int(spans[0][1], 16):
                    raise RuntimeError('expected one bounded PoolVolume::flush_inner symbol in the installed CLI')
                (out / 'clean-ublk-flush-symbol').write_text(' '.join(spans[0]) + '\n')
            injector = 'checkpoint-cut'
        elif opts.ordinary_ublk_reuse or opts.ordinary_ublk_receipt_witness or opts.clean_raw_root or opts.clean_mirror_receipt or opts.ordinary_native_checkpoint:
            files.append((here / 'volume-fence', 'volume-fence'))
            injector = 'checkpoint-cut' if (opts.reuse_mirror_cut or opts.ordinary_ublk_receipt_witness or
                                              opts.raw_retirement_read_retry or
                                              opts.raw_predecessor_read_retry or
                                              opts.raw_omission_read_retry) else None
        elif opts.ordinary_ublk_fence or opts.ordinary_ublk_map or opts.ordinary_ublk_status or opts.ordinary_ublk_siblings or opts.ordinary_ublk_startup or opts.volume_snapshot_scrub or opts.import_pid_reuse:
            files.append((here / 'volume-fence', 'volume-fence'))
            injector = 'checkpoint-cut'
        elif opts.ordinary_fuse:
            files.append((here / 'ordinary-fuse', 'ordinary-fuse'))
            injector = 'checkpoint-cut'
        else:
            injector = None if opts.owner_loss else 'torn'
        if opts.mirror_rebuild or opts.mirror_grant_rebuild:
            files.append((here / 'mirror-rebuild', 'mirror-rebuild'))
        if opts.mirror_rebuild or opts.mirror_grant_rebuild or opts.mixed_sustained_survivor:
            files.append((opts.jq, 'bin/jq'))
        if opts.mirror_rebuild:
            (out / 'rebuild-cut-mode').write_text(opts.mirror_rebuild)
            (out / 'test-key').write_text(os.urandom(32).hex())
            for name in ('old', 'new', 'later'):
                (out / name).write_bytes(hashlib.shake_256(name.encode()).digest(128 * 1024 + 313))
            injector = None
            run('cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                here.parent / 'missing-mirror-rebuild/cut.c', '-o', out / 'rebuild-cut.so', '-ldl')
        if opts.volume_scrub:
            (out / 'check-live-volume').touch()
        if opts.volume_scrub_mirror:
            (out / 'check-mirror-volume').touch()
        if not opts.ordinary_fuse and isinstance(opts.ublk, Path):
            files.append((opts.ublk, 'ublk.ko'))
        for candidate, name in files:
            shutil.copyfile(candidate, out / name)
            (out / name).chmod(0o755)
        (out / 'bin/sh').symlink_to('busybox')
        source = 'mixed-consumer.c' if mixed_guest(opts) else 'consumer.c'
        if opts.mirror_grant_cut:
            source = 'mirror-grants.c'
            injector = None
        thread_flags = ('-pthread',) if source == 'mixed-consumer.c' else ()
        run('cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-static', *thread_flags, here / source,
            '-o', out / 'bin/m2-consumer')
        if injector:
            run('cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-shared', '-fPIC',
                here / f'{injector}.c', '-o', out / f'{injector}.so', '-ldl', '-pthread')
        stall_siblings = ('group-cut', 'group-mirror-cut', 'admin-close', 'dsync') + MIRROR_CEILING_MODES
        if opts.ordinary_ublk_status or opts.ordinary_ublk_siblings in stall_siblings:
            run('cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-shared', '-fPIC',
                here.parent / 'local-read-progress/stall.c', '-o', out / 'stall.so', '-ldl')
        runtime = set(elf_runtime_paths(opts.cli))
        if opts.mirror_rebuild or opts.mirror_grant_rebuild or opts.mixed_sustained_survivor:
            runtime.update(elf_runtime_paths(opts.jq))
        for source in sorted(runtime):
            lib = out / source.relative_to('/')
            lib.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, lib)
            lib.chmod(0o755)
        # The guest runs the tested foreground CLI as root, without a mount helper.
        with (dst / 'boot.cpio').open('wb') as archive:
            names = list(map(lambda p: './' + str(p.relative_to(out)), sorted(out.rglob('*'))))
            run('cpio', '--null', '--quiet', '-o', '-H', 'newc', cwd=out,
                input=('\0'.join(names) + '\0').encode(), stdout=archive)
        run('gzip', '-1', dst / 'boot.cpio')


def boot(opts, mode, disk, cut_when=(), expect=(), forbid=(), members=(), extra_cmdline="",
         console=None, exit_status=0, nvme_serial=None):
    dst = opts.artifacts
    kvm = opts.ordinary_ublk_queue_loss or opts.ordinary_native_checkpoint or opts.ordinary_ublk_fence or opts.ordinary_ublk_reuse or opts.ordinary_ublk_receipt_witness or opts.clean_raw_root or bool(members) or opts.ordinary_fuse_snapshots or opts.ordinary_fuse_mixed_io or mixed_guest(opts) or opts.ordinary_ublk_map or opts.ordinary_ublk_status or opts.ordinary_ublk_siblings or opts.ordinary_ublk_startup or opts.volume_snapshot_scrub or opts.import_pid_reuse
    kernel = dst / 'bzImage' if opts.external_boot else opts.kernel
    argv = guest_command(kernel, dst / 'boot.cpio.gz', mode, disk, members,
                         kvm=kvm, extra_cmdline=extra_cmdline, nvme_serial=nvme_serial)
    pressure = (opts.ordinary_fuse_pressure or opts.mixed_pressure or
                opts.mixed_resize_pressure or opts.mixed_hold_pressure)
    seconds = 420 if opts.ordinary_native_checkpoint or opts.mixed_pressure_mirror or opts.ordinary_ublk_reuse or opts.raw_inventory_fence else 220 if pressure or opts.ordinary_ublk_siblings else 55
    if opts.mixed_export or opts.mixed_shutdown or opts.volume_snapshot_scrub:
        seconds = 220
    if mode.startswith('mixed-sustained-cold:reclaim-'):
        seconds = 90
    if mode.startswith('mixed-release-'):
        seconds = 220 if opts.mixed_release_oversized else 90
    if mode == "rebuild-grants" or mode.startswith(("mixed-sustained-write:", "mixed-sustained-rebuild:", "mixed-grant-")):
        seconds = 1200
    return run_guest(argv, dst, mode, seconds, cut_when, expect, forbid, console, exit_status)


def guest_command(kernel, initrd, mode, disk, members, *, kvm, extra_cmdline='', nvme_serial=None):
    machine, cpu = ('q35,accel=kvm', 'host') if kvm else ('q35,accel=tcg', 'max')
    argv = ['qemu-system-x86_64', '-machine', machine, '-cpu', cpu,
            '-smp', '2', '-m', '1024M', '-no-user-config', '-nodefaults', '-display', 'none',
            '-nic', 'none', '-monitor', 'none', '-serial', 'stdio', '-no-reboot',
            '-kernel', kernel, '-initrd', initrd,
            '-append', f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 tidefs_m2={mode} {extra_cmdline}',
            '-drive', f'if=none,id=a,format=raw,file={disk},cache=none',
            '-device', 'virtio-blk-pci,drive=a,serial=tidefs-m2-test']
    if nvme_serial is not None:
        # Rehearse a namespace that uses the kernel's vendor, serial,
        # model and NSID tuple rather than a UUID or EUI descriptor.
        argv[-1] = f'nvme,drive=a,use-intel-id=off,serial={nvme_serial}'
    for name, path in zip('bcd', members):
        serial = 'tidefs-mirror-b' if name == 'b' else f'tidefs-ec-{name}'
        argv.extend(['-drive', f'if=none,id={name},format=raw,file={path},cache=none',
                     '-device', f'virtio-blk-pci,drive={name},serial={serial}'])
    return argv


def run_guest(argv, dst, mode, seconds, cut_when=(), expect=(), forbid=(), console=None, exit_status=0):
    seen = []
    with sp.Popen(argv, stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.STDOUT) as vm, \
            (dst / f'{console or mode}.console').open('xb') as log, selectors.DefaultSelector() as poll:
        poll.register(vm.stdout, selectors.EVENT_READ)
        deadline = time.monotonic() + seconds
        pending = b''
        try:
            while (remaining := deadline - time.monotonic()) > 0:
                if not poll.select(remaining):
                    break
                data = os.read(vm.stdout.fileno(), 65536)
                if not data:
                    break
                received = time.monotonic_ns()
                log.write(data)
                log.flush()
                *lines, pending = (pending + data).split(b'\n')
                seen.extend(raw.rstrip(b'\r').decode(errors='replace') for raw in lines)
                if cut_when and all(any(line.startswith(m) for line in seen) for m in cut_when):
                    vm.kill()
                    if mode == 'mixed-sustained-write:concurrent':
                        delay = time.monotonic_ns() - received
                        log.write(f'\nM2-host: marker read to SIGKILL sent {delay} ns\n'.encode())
                    if vm.wait(timeout=5) != -signal.SIGKILL:
                        raise RuntimeError(f'{mode}: no abrupt machine termination')
                    log.write(b'\nM2-host: SIGKILL QEMU at observed phase markers\n')
                    break
            else:
                raise RuntimeError(f'{mode}: guest timeout')
            # QEMU can close its console before releasing its devices.
            rc = vm.wait(timeout=15)
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait(timeout=5)
    if any(s in line for s in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall') for line in seen):
        raise RuntimeError(f'{mode}: kernel failure; check console')
    for key in (*cut_when, *expect):
        if sum(line.startswith(key) for line in seen) != 1:
            raise RuntimeError(f'{mode}: expected exactly one {key!r}; check console')
    for key in forbid:
        if any(line.startswith(key) for line in seen):
            raise RuntimeError(f'{mode}: unexpected {key!r}; check console')
    if cut_when and any(line.startswith('M2:exit=') for line in seen):
        raise RuntimeError(f'{mode}: unexpected guest shutdown at cut point')
    if cut_when and rc != -signal.SIGKILL:
        raise RuntimeError(f'{mode}: ended without observed crash, status={rc}')
    if not cut_when and (rc != 0 or seen.count(f'M2:exit={exit_status}') != 1):
        raise RuntimeError(f'{mode}: unsuccessful guest exit, status={rc}; check console')
    for line in seen:
        if line.startswith('M2:'):
            print(line, flush=True)
    if cut_when:
        print(f'{mode}: cut the whole VM', flush=True)
    return seen


def clean_mirror_receipt(opts):
    seed = tuple(opts.artifacts / f'mirror-seed-{member}.raw' for member in 'ab')
    for disk in seed:
        with disk.open('xb') as image:
            image.truncate(16 << 20)
    boot(opts, 'volume-fence-witness-mirror-seed', seed[0], members=seed[1:],
         expect=('M2:ublk-receipt-witness-seed',))
    if opts.mirror_receipt_body or opts.mirror_root:
        clean_mirror_receipt_damage(opts, seed)
        if opts.mirror_root:
            clean_mirror_receipt_selectors(opts, seed, ('healthy',))
        return
    clean_mirror_receipt_selectors(opts, seed, ('lost-b', 'lost-a', 'healthy'))


def clean_mirror_receipt_selectors(opts, seed, arms):
    for arm in arms:
        disks = tuple(opts.artifacts / f'mirror-{arm}-{member}.raw' for member in 'ab')
        for source, disk in zip(seed, disks):
            shutil.copyfile(source, disk)
        phase = f'witness-clean-mirror-{arm}'
        expected = ('M2:ublk-receipt-live-mate-healthy',) if arm == 'healthy' else (
            'M2:ublk-receipt-live-mate-erased', 'M2:ublk-receipt-live-mate-refused')
        boot(opts, f'volume-fence-{phase}', disks[0], members=disks[1:],
             cut_when=(f'M2:ublk-receipt-{phase}-checked',), expect=expected)
        boot(opts, f'volume-fence-witness-cold-after-{phase}', disks[0], members=disks[1:], expect=(
            'M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact',
            'M2:ublk-receipt-clean-advanced'))


def clean_mirror_receipt_damage(opts, seed):
    marker = 'M2:ublk-mirror-clean-body-flush '
    subject = 'root' if opts.mirror_root else 'body'
    failures = []
    for arm in ('a', 'b', 'both'):
        disks = tuple(opts.artifacts / f'mirror-{subject}-{arm}-{member}.raw' for member in 'ab')
        for source, disk in zip(seed, disks):
            shutil.copyfile(source, disk)
        phase = f'witness-clean-mirror-{subject}-{arm}'
        seen = boot(opts, f'volume-fence-{phase}', disks[0], members=disks[1:],
                    cut_when=(f'M2:ublk-receipt-{phase}-checked',), expect=(marker,))
        fields = next(line.removeprefix(marker).split() for line in seen if line.startswith(marker))
        result = {key: int(value) for key, value in (field.split('=') for field in fields)}
        expected = 'M2:mirror-body-acked' if opts.observe_mirror_receipt_body else 'M2:mirror-body-fenced'
        if expected not in seen:
            failures.append(f'{phase}: expected {expected}, observed {result}')
        images = [disk.read_bytes() for disk in disks]
        boot(opts, f'volume-fence-witness-mirror-{subject}-cold', disks[0], members=disks[1:],
             console=f'{phase}-cold', expect=(f'M2:mirror-{subject}-cold-refused',),
             extra_cmdline=f'tidefs_bad_receipt_offset={result["first"] + 96}' if not opts.mirror_root else '')
        if [disk.read_bytes() for disk in disks] != images:
            raise RuntimeError(f'{phase}: cold refusal modified the mirror')
        restored = tuple(opts.artifacts / f'mirror-restored-{arm}-{member}.raw' for member in 'ab')
        order = ('second', 'first') if arm == 'b' else ('first', 'second')
        for disk, image, offset in zip(restored, images, (result[key] for key in order)):
            if offset:
                at = offset if opts.mirror_root else offset + 96 + 76
                image = image[:at] + bytes([image[at] ^ 0x80]) + image[at + 1:]
            disk.write_bytes(image)
        boot(opts, f'volume-fence-witness-cold-after-witness-clean-mirror-{subject}-restored',
             restored[0], members=restored[1:], console=f'{phase}-restored',
             expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact',
                     'M2:ublk-receipt-clean-advanced'))
    if failures:
        raise RuntimeError('; '.join(failures))


def clean_raw_root(opts):
    seed = opts.artifacts / 'seed.raw'
    with seed.open('xb') as image:
        image.truncate(16 << 20)
    boot(opts, 'volume-fence-witness-seed', seed, expect=('M2:ublk-receipt-witness-seed',))
    disk = opts.artifacts / 'root-damaged.raw'
    shutil.copyfile(seed, disk)
    marker = 'M2:ublk-clean-root-flush '
    seen = boot(opts, 'volume-fence-witness-clean-root-lost', disk,
                cut_when=('M2:ublk-receipt-witness-clean-root-lost-checked',), expect=(marker,))
    result = dict(field.split('=') for line in seen if line.startswith(marker)
                  for field in line.removeprefix(marker).split())
    offset = int(result['offset'])
    damaged = disk.read_bytes()
    boot(opts, 'volume-fence-witness-refuse-root', disk,
         expect=('M2:ublk-selected-root-damage-refused',))
    if disk.read_bytes() != damaged:
        raise RuntimeError('cold refusal changed the damaged singleton')
    restored = opts.artifacts / 'root-restored.raw'
    restored.write_bytes(damaged[:offset] + bytes([damaged[offset] ^ 0x80]) + damaged[offset + 1:])
    exact = ('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact',
             'M2:ublk-receipt-clean-advanced')
    boot(opts, 'volume-fence-witness-cold-after-witness-clean-root-restored', restored, expect=exact)
    if (result['result'], result['errno']) != ('-1', str(errno.EIO)):
        raise RuntimeError(f'clean flush did not refuse the damaged Pool root: {result}')
    healthy = opts.artifacts / 'root-healthy.raw'
    shutil.copyfile(seed, healthy)
    boot(opts, 'volume-fence-witness-clean-healthy', healthy,
         cut_when=('M2:ublk-receipt-witness-clean-healthy-checked',),
         expect=('M2:ublk-receipt-live-mate-healthy',))
    boot(opts, 'volume-fence-witness-cold-after-witness-clean-healthy', healthy, expect=exact)


def ordinary_ublk_receipt_witness(opts):
    seed = opts.artifacts / 'seed.raw'
    with seed.open('xb') as image:
        image.truncate(16 << 20)
    boot(opts, 'volume-fence-witness-seed', seed, expect=('M2:ublk-receipt-witness-seed',))
    disk = opts.artifacts / 'singleton.raw'
    cut_image = opts.artifacts / 'between-selectors.raw'
    shutil.copyfile(seed, disk)
    shutil.copyfile(seed, cut_image)
    ack = 'M2:ublk-receipt-witness-acked'
    boot(opts, 'volume-fence-witness-write', disk, cut_when=(ack,))
    marker = 'M2:ublk-witness-before-second-selector '
    seen = boot(opts, 'volume-fence-witness-cut-between', cut_image, cut_when=(marker,), forbid=(ack,))
    cut = dict(field.split('=') for line in seen if line.startswith(marker)
               for field in line.removeprefix(marker).split())
    # The canonical receipt selectors are separate from the span selectors.
    offsets = (282624, 286720)
    witness = 290816
    length = RAW_CHOICE_BYTES
    pristine, before, interrupted = (path.read_bytes() for path in (disk, seed, cut_image))
    first, second = [pristine[start:start + length] for start in offsets]
    generation, birth = struct.unpack_from('<QQ', first)
    if first != second or first != pristine[witness:witness + length] or not generation or not birth:
        raise RuntimeError('acknowledged seed did not converge its nonempty receipt choices')
    ahead, behind = offsets[generation & 1], offsets[(generation & 1) ^ 1]
    old = before[behind:behind + length]
    observed = interrupted[ahead:ahead + length]
    if (int(cut['offset']) != behind or int(cut['generation']) != generation
            or before[ahead:ahead + length] != old
            or struct.unpack_from('<Q', old)[0] + 1 != generation
            or observed not in (old, first)
            or interrupted[behind:behind + length] != old
            or interrupted[witness:witness + length] != first):
        raise RuntimeError('between-selector cut did not leave the exact predecessor and intended successor witness')
    selected = observed == first
    print(f'M2-host: between-selector cut preserved {int(selected)} successor normal copies', flush=True)

    def write_arm(name, content):
        arm = opts.artifacts / f'{name}.raw'
        with arm.open('xb') as image:
            image.write(content)
            image.flush()
            os.fdatasync(image.fileno())
        return arm

    def recover(name, arm, *, selected=True):
        state = 'live' if selected else 'predecessor'
        advance = () if selected else ('M2:ublk-receipt-predecessor-advanced',)
        boot(opts, f'volume-fence-witness-cold-{name}', arm, expect=(
            f'M2:ublk-receipt-witness-{state}-exact', 'M2:ublk-receipt-witness-snapshot-exact', *advance))

    def refuse(mode, arm, content, expect, extra_cmdline=''):
        boot(opts, mode, arm, expect=(expect,), extra_cmdline=extra_cmdline)
        if arm.read_bytes() != content:
            raise RuntimeError(f'{mode}: refused standalone attach changed the member')

    for arm, expected in [('witness-clean-lost', ('M2:ublk-receipt-live-mate-erased',
                                                 'M2:ublk-receipt-live-mate-refused')),
                          ('witness-clean-healthy', ('M2:ublk-receipt-live-mate-healthy',))]:
        live = write_arm(arm, before)
        boot(opts, f'volume-fence-{arm}', live,
             cut_when=(f'M2:ublk-receipt-{arm}-checked',), expect=expected)
        boot(opts, f'volume-fence-witness-cold-after-{arm}', live, expect=(
            'M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact',
            'M2:ublk-receipt-clean-advanced'))

    live = write_arm('witness-clean-body-lost', before)
    marker = 'M2:ublk-receipt-clean-body-flush '
    seen = boot(opts, 'volume-fence-witness-clean-body-lost', live,
                cut_when=('M2:ublk-receipt-witness-clean-body-lost-checked',), expect=(marker,))
    result = next(line.removeprefix(marker).split() for line in seen if line.startswith(marker))
    damaged_frame = int(dict(field.split('=') for field in result)['offset'])
    damaged = live.read_bytes()
    boot(opts, 'volume-fence-witness-refuse-body', live, console='witness-clean-body-cold-refusal',
         expect=('M2:ublk-selected-body-damage-refused',), extra_cmdline=f'tidefs_bad_receipt_offset={damaged_frame + 96}')
    if live.read_bytes() != damaged:
        raise RuntimeError('cold refusal changed the damaged singleton')
    restored = bytearray(damaged)
    restored[damaged_frame + 96 + 76] ^= 0x80
    boot(opts, 'volume-fence-witness-cold-after-witness-clean-body-restored',
         write_arm('witness-clean-body-restored', restored), expect=(
             'M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact',
             'M2:ublk-receipt-clean-advanced'))

    name = 'cut-successor' if selected else 'cut-predecessor'
    recover(name, write_arm(name, interrupted), selected=selected)
    if not selected:
        # Construct the other allowed persistence outcome with the exact
        # first normal choice from the acknowledged control. Keep the
        # original crash image unchanged and identify this arm separately.
        interrupted = interrupted[:ahead] + first + interrupted[ahead + length:]
        print('M2-host: constructed split pair on a copy of the cut image', flush=True)
        recover('constructed-split', write_arm('constructed-split', interrupted))
    live_mate = write_arm('live-mate', before)
    boot(opts, 'volume-fence-witness-live-mate', live_mate,
         cut_when=('M2:ublk-receipt-witness-live-mate-checked',),
         expect=('M2:ublk-receipt-live-mate-erased', 'M2:ublk-receipt-live-mate-refused'))
    recover('after-live-mate-loss', live_mate)
    # Damage the selected receipt body, not the selectors, frame, or old
    # receipt. The two selectors still authenticate, but the only selected
    # successor body fails authentication. The old selector is not a fallback.
    frame = b'VLOSREC1'
    positions = []
    at = interrupted.find(frame, offsets[-1] + 4096)
    while at != -1:
        if (interrupted[at+56:at+64] == b'TFSPRCPT'
                and interrupted[at+16:at+24] == struct.pack('<Q', birth)
                and interrupted[at+96:at+104] == b'TFSPRC3\0'):
            positions.append(at)
        at = interrupted.find(frame, at + len(frame))
    if len(positions) != 1:
        raise RuntimeError('could not locate one exact selected receipt frame from the split pair')
    damaged = bytearray(interrupted)
    payload_offset = positions[0] + 96
    damaged[payload_offset + 76] ^= 0x80
    refuse('volume-fence-witness-refuse-body', write_arm('split-damaged-body', damaged),
           damaged, 'M2:ublk-selected-body-damage-refused',
           f'tidefs_bad_receipt_offset={payload_offset}')

    # Keep the header, payload, footer, and compact checksum intact. Only
    # the full record digest in the trailer is wrong.
    payload_len = struct.unpack_from('<Q', interrupted, positions[0] + 24)[0]
    trailer = payload_offset + payload_len + 16
    if interrupted[trailer:trailer + 8] != b'VLOSINT4':
        raise RuntimeError('selected receipt has no production integrity trailer')
    record_digest_offset = trailer + 48
    damaged = bytearray(interrupted)
    damaged[record_digest_offset] ^= 0x80
    refuse('volume-fence-witness-refuse-record-digest', write_arm('split-damaged-record-digest', damaged),
           damaged, 'M2:ublk-selected-record-digest-refused',
           f'tidefs_bad_receipt_offset={record_digest_offset}')

    for name, erased in [('intact', ()), ('first', offsets[:1]),
                         ('second', offsets[1:]), ('witness-only', offsets),
                         ('all', (*offsets, witness))]:
        image = bytearray(pristine)
        for start in erased:
            image[start:start + length] = bytes(length)
        arm = write_arm(name, image)
        if name == 'all':
            refuse('volume-fence-witness-refuse', arm, image, 'M2:ublk-no-receipt-witness-refused')
        else:
            recover(name, arm)


def mirror_rebuild(opts):
    dst = opts.artifacts
    survivor, missing, candidate, wrong = [dst / f'{name}.raw' for name in
                                           ('survivor', 'missing', 'candidate', 'wrong')]
    for path in (survivor, missing, candidate, wrong):
        with path.open('xb') as f:
            f.truncate(128 << 20)

    def digest(path):
        with path.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    blank = digest(candidate)
    boot(opts, 'rebuild-seed', survivor, members=(missing,), expect=('M2:rebuild-seed-exported',))
    absent = digest(missing)
    boot(opts, 'rebuild-cut', survivor, members=(candidate,), cut_when=('M2:rebuild-cut-pending',))
    after_cut = digest(candidate)
    if (after_cut == blank) != (opts.mirror_rebuild == 'blank'):
        raise RuntimeError('replacement media do not match the observed cut phase')
    # Retain exact interrupted bytes before allowing the retry to modify them.
    for path in (survivor, candidate):
        sp.run(['cp', '--sparse=always', path, dst / f'cut-{path.name}'], check=True)
    history = boot(opts, 'rebuild-resume', survivor, members=(candidate, wrong), expect=(
        'M2:rebuild-prior-bytes-pending ', 'M2:rebuild-wrong-target-unchanged',
        'M2:rebuild-same-target-exported ',
    ))
    pending = next(line.split()[-1] for line in history
                   if line.startswith('M2:rebuild-prior-bytes-pending '))
    committed = next(line.split()[-1] for line in history
                     if line.startswith('M2:rebuild-same-target-exported '))
    if pending != committed or digest(missing) != absent or digest(wrong) != blank:
        raise RuntimeError('retry did not preserve the pending replacement identity or touched uninvolved media')
    before_read_only = (digest(survivor), digest(candidate))
    boot(opts, 'rebuild-reopen', survivor, members=(candidate,),
         expect=(f'M2:rebuild-fresh-live-and-snapshot-exact {committed}',))
    if (digest(survivor), digest(candidate)) != before_read_only:
        raise RuntimeError('read-only report or reopen changed member bytes')
    with (dst / 'media.sha256').open('x') as out:
        for path in sorted(dst.glob('*.raw')):
            print(digest(path), path.name, file=out)


def ordinary_fuse(opts):
    dst = opts.artifacts
    disk = dst / 'member-state.raw'
    with disk.open('xb') as image:
        image.truncate(128 * 1024 * 1024)
    boot(opts, 'fuse-seed', disk, expect=('M2:fuse-seed-exported',))
    boot(opts, 'fuse-cut', disk, cut_when=('M2:fuse-before-first-selector ',),
         forbid=('M2:fuse-unexpected-ack',))
    interrupted = dst / 'before-first-selector.raw'
    shutil.copyfile(disk, interrupted)
    boot(opts, 'fuse-verify', disk,
         expect=('M2:fuse-predecessor-recovered', 'M2:fuse-reopen-exact'))
    with (dst / 'sha256.txt').open('x') as out:
        for path in (opts.cli, opts.kernel, interrupted):
            with path.open('rb') as f:
                print(hashlib.file_digest(f, 'sha256').hexdigest(), path, file=out)


def ordinary_first_publication(opts):
    disk = opts.artifacts / 'unpublished.raw'
    with disk.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'fuse-first-cut', disk, cut_when=('M2:fuse-before-first-selector ',),
         forbid=('M2:fuse-first-unexpected-mount-return',))
    boot(opts, 'fuse-first-recover', disk, expect=('M2:fuse-first-published-and-exact',))


def ordinary_receipt_damage(opts, *, choice_loss=False):
    # Observe the surviving choices before changing either image. Both fault
    # modes compare captures from the same exported predecessor.
    dst = opts.artifacts
    seed = dst / 'seed.raw'
    with seed.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'fuse-seed', seed, expect=('M2:fuse-seed-exported',))
    receipt_marker = 'M2:fuse-prepared-receipt '
    ack_marker = 'M2:fuse-receipt-acked'
    refused_marker = 'M2:fuse-receipt-damage-refused'
    previous_marker = 'M2:fuse-receipt-predecessor-exact'
    receipt_identities = []
    results = []
    for phase in ('cut', 'ack'):
        disk = dst / f'receipt-{phase}.raw'
        shutil.copyfile(seed, disk)
        markers = (receipt_marker, ack_marker) if phase == 'ack' else (receipt_marker,)
        forbidden = ('M2:fuse-unexpected-ack',) + ((ack_marker,) if phase == 'cut' else ())
        lines = boot(opts, f'fuse-receipt-{phase}', disk, cut_when=markers, forbid=forbidden)
        line, = [line for line in lines if line.startswith(receipt_marker)]
        if phase == 'ack' and lines.index(line) >= lines.index(ack_marker):
            raise RuntimeError('client acknowledged before the observed receipt')
        receipt = dict(field.split('=') for field in line.removeprefix(receipt_marker).split())
        offset, generation = int(receipt['offset']), int(receipt['generation'])
        if phase == 'ack' and not choice_loss:
            # The refusal arm must differ from a readable successor only by
            # the injected fault. Never let the control boot touch its image.
            control = dst / 'receipt-ack-control.raw'
            shutil.copyfile(disk, control)
            boot(opts, 'fuse-receipt-successor', control,
                 expect=('M2:fuse-receipt-successor-exact',))
        with disk.open('r+b') as image:
            if not 96 <= offset < seed.stat().st_size - 112:
                raise RuntimeError(f'{phase}: invalid receipt offset {offset}')
            image.seek(offset - 96)
            header = image.read(96)
            if header[:8] != b'VLOSREC1' or header[15] != 2 or header[56:64] != b'TFSPRCPT':
                raise RuntimeError(f'{phase}: not a framed prepared receipt record')
            birth, length = struct.unpack_from('<QQ', header, 16)
            if length <= 76 or offset + length + 128 > seed.stat().st_size:
                raise RuntimeError(f'{phase}: truncated receipt body')
            body_prefix = image.read(77)
            if body_prefix[:8] != b'TFSPRC3\0' or not birth:
                raise RuntimeError(f'{phase}: wrong receipt body or birth')
            receipt_identities.append((body_prefix[8:40], body_prefix[48:56], generation))
            choices = []
            for position in (282624, 286720, 290816):
                image.seek(position)
                choices.append(image.read(RAW_CHOICE_BYTES))
            left, right, witness = choices
            if (left != right or struct.unpack_from('<QQ', witness) != (generation, birth) or
                    (phase == 'cut' and (struct.unpack_from('<Q', left)[0] + 1 != generation or
                                         struct.unpack_from('<Q', left, 8)[0] == birth)) or
                    (phase == 'ack' and left != witness)):
                raise RuntimeError(f'{phase}: surviving selectors do not prove the observed boundary')
            if not choice_loss:
                image.seek(offset + 76)
                image.write(bytes((body_prefix[76] ^ 0x80,)))
                image.flush()
                os.fsync(image.fileno())
                image.seek(offset)
                modified = image.read(77)
                if modified != body_prefix[:76] + bytes((body_prefix[76] ^ 0x80,)):
                    raise RuntimeError(f'{phase}: the exact receipt fault was not persisted')
        if choice_loss:
            check_ordinary_choice_loss(opts, disk, phase)
            continue
        print(f'M2-host: {phase} damaged receipt birth={birth} at payload offset={offset}', flush=True)
        lines = boot(opts, f'fuse-receipt-probe:{offset}:{phase}', disk)
        outcomes = [line for line in lines if line in (refused_marker, previous_marker)]
        if len(outcomes) != 1:
            raise RuntimeError(f'{phase}: no unique recovery outcome')
        results.append(outcomes[0])
    if receipt_identities[0] != receipt_identities[1]:
        raise RuntimeError('the two cuts did not observe the same receipt identity and generation')
    if not choice_loss and results != [previous_marker, refused_marker]:
        raise RuntimeError(f'receipt recovery contract not met: {results}')


def check_ordinary_choice_loss(opts, capture, phase):
    # Erase only the authenticated choice bytes. Verify all other bytes,
    # including the receipt and its data dependencies, remain from capture.
    offsets = (282624, 286720, 290816)
    if phase == 'cut':
        cases = [('cut-missing-first', (0,), 'predecessor'),
                 ('cut-missing-second', (1,), 'predecessor')]
    else:
        cases = [('ack-intact', (), 'successor'),
                 ('ack-witness-only', (0, 1), 'successor'),
                 ('ack-first-only', (1, 2), 'successor'),
                 ('ack-second-only', (0, 2), 'successor'),
                 ('ack-no-choice', (0, 1, 2), 'refused')]
    def media_digest(path):
        with path.open('rb') as image:
            return hashlib.file_digest(image, 'sha256').hexdigest()

    for name, erase, outcome in cases:
        arm = opts.artifacts / (name + '.raw')
        shutil.copyfile(capture, arm)
        with capture.open('rb') as original, arm.open('r+b') as image:
            for i in erase:
                if os.pwrite(image.fileno(), bytes(RAW_CHOICE_BYTES), offsets[i]) != RAW_CHOICE_BYTES:
                    raise RuntimeError(f'{name}: short choice erasure')
            image.flush()
            os.fdatasync(image.fileno())
            pos = 0
            while block := original.read(1 << 20):
                expected = bytearray(block)
                for i in erase:
                    offset = offsets[i] - pos
                    if 0 <= offset < len(block):
                        expected[offset:offset + RAW_CHOICE_BYTES] = bytes(RAW_CHOICE_BYTES)
                if image.read(len(block)) != expected:
                    raise RuntimeError(f'{name}: media differs outside requested erasures at {pos}')
                pos += len(block)
        before = media_digest(arm)
        mode = f'fuse-choice-{outcome}'
        boot(opts, mode, arm, console=name, expect=(f'M2:{mode}',))
        if media_digest(arm) != before:
            raise RuntimeError(f'{name}: cold read-only import changed the member')
        print(f'M2-host: {name} {outcome} unchanged={before}', flush=True)


def selected_span(disk, *, offset=0, member_bytes=None):
    # Inspect settled cuts only. A matching pair can select an ordinary
    # span seal. The cold owner authenticates the descriptor and payload.
    with disk.open('rb') as image:
        fd = image.fileno()
        available = os.fstat(fd).st_size - offset
        if member_bytes is None:
            member_bytes = available
        if member_bytes > available:
            raise RuntimeError(f'{disk}: truncated member')
        limit = member_bytes - 262144  # trailing Pool label
        first, second = (os.pread(fd, 88, offset + at) for at in (274432, 278528))
        if len(first) != 88 or first != second or first[:8] != b'TFRAWSEL':
            raise RuntimeError(f'{disk}: expected matching raw span selectors')
        generation, tip = struct.unpack_from('<QQ', first, 8)
        if generation < 2 or tip < 294912 or tip % 4096 or tip + 4096 > limit:
            raise RuntimeError(f'{disk}: invalid raw span pointer: {generation=} {tip=}')
        descriptor = os.pread(fd, 144, offset + tip)
    if (len(descriptor) != 144 or descriptor[:8] != b'TFRAWDES' or
            descriptor[8:16] != first[8:16] or descriptor[112:] != first[24:56]):
        raise RuntimeError(f'{disk}: descriptor differs from selector at {tip=}')
    size = struct.unpack_from('<Q', descriptor, 72)[0]
    if size and (not 17 <= size <= 32 << 20 or tip + 4096 + size > limit):
        raise RuntimeError(f'{disk}: invalid inventory extent: {tip=} {size=}')
    return generation, tip, size


def verify_inventory_selectors(disk):
    generation, tip, size = selected_span(disk)
    if generation <= 2 or not size:
        raise RuntimeError(f'{disk}: expected a selected online inventory: {generation=} {tip=} {size=}')
    return generation, tip, size


def ordinary_native_checkpoint(opts):
    disk = opts.artifacts / 'singleton.raw'
    with disk.open('xb') as image:
        image.truncate(16 << 20)
    exact = 'M2:checkpoint-volume-2048-exact'
    boot(opts, 'volume-fence-reuse-clean-checkpoint', disk,
         expect=(exact, 'M2:standalone-reuse-4096-exact', 'M2:standalone-checkpoint-clean-export'))
    epoch, tip, size = verify_inventory_selectors(disk)
    print(f'Selected inventory: {epoch=} {tip=} {size=}', flush=True)
    control = opts.artifacts / 'ublk-control.raw'
    shutil.copyfile(disk, control)
    boot(opts, 'volume-fence-reuse-checkpoint-ublk', control, expect=(exact,))
    args = {'extra_cmdline': 'bdev_allow_write_mounted=0'}
    if opts.expect_native_checkpoint_refusal:
        boot(opts, 'volume-fence-reuse-native-baseline', disk,
             expect=('M2:standalone-checkpoint-reuse-native-baseline',), **args)
        return
    boot(opts, 'volume-fence-reuse-native-clean', disk,
         expect=(exact, 'M2:standalone-checkpoint-reuse-native-clean'), **args)
    damaged = opts.artifacts / 'damaged-inventory.raw'
    shutil.copyfile(disk, damaged)
    with damaged.open('r+b') as image:
        image.seek(tip + 4096)
        prior = image.read(1)[0]
        image.seek(tip + 4096)
        image.write(bytes([prior ^ 1]))
    boot(opts, 'volume-fence-reuse-native-bad-inventory', damaged,
         expect=('M2:standalone-checkpoint-reuse-native-bad-inventory',), **args)


def verify_release_refill(members, seen):
    # Match the entire new 64 KiB payload, not a magic prefix or object count.
    needle = bytearray()
    for x in range(0xa3000, 0xa3010):
        for _ in range(4096):
            x ^= (x << 13) & 0xffffffff
            x ^= x >> 17
            x ^= (x << 5) & 0xffffffff
            needle.append(x & 0xff)
    for member, name in zip(members, "ab"):
        marker = f"M2:release-victim-births /dev/vd{name} "
        verify_inventory_selectors(member)
        births = next(line for line in seen if line.startswith(marker)).split()[2:]
        victims = [tuple(map(int, row.split(':'))) for row in births]
        if len(set(victims)) != 120:
            raise RuntimeError(f'{member.name}: did not observe 120 distinct live victim records')
        with member.open('rb') as image, mmap.mmap(image.fileno(), 0, access=mmap.ACCESS_READ) as media:
            body = media.find(needle)
            if body < 96 or media.find(needle, body + 1) != -1:
                raise RuntimeError('new payload did not land in exactly one raw frame')
            offset = body - 96
            birth, length = struct.unpack_from('<QQ', media, offset + 16)
            if media[offset:offset+8] != b'VLOSREC1' or media[offset+15] != 0 or length != len(needle):
                raise RuntimeError('new bytes lack the exact raw payload header')
            for old, old_birth in victims:
                start = max(body, old + 96)
                end = min(body + length, old + 96 + length)
                if start < end and old_birth < birth:
                    print(f'M2:release-physical-reuse member={member.name} victim={old}:{old_birth} new={offset}:{birth} '
                          f'overwritten_payload_bytes={end-start}', flush=True)
                    break
            else:
                raise RuntimeError('new payload did not overwrite a previously observed victim payload')


def mixed_release_reuse(opts):
    def disposable(arm):
        disk = opts.artifacts / f'{arm}.raw'
        with disk.open('xb') as image:
            image.truncate(16 << 20)
        return disk

    common = ('M2:release-victim-synced', 'M2:release-prefill-synced', 'M2:mixed-release-synced')
    mode = 'mixed-release-live:volume-first'
    if opts.mixed_release_inventory_cut:
        for phase, marker, generations in (
            ('before', 'M2:release-before-inventory ', (2, 2)),
            ('first', 'M2:release-first-inventory-synced ', (2, 3)),
        ):
            disk = disposable(phase)
            peers = (disposable(f'{phase}-b'),) if opts.mixed_release_mirror else ()
            seen = boot(opts, mode, disk, members=peers, console=f'release-{phase}',
                 extra_cmdline=f'tidefs_release_pressure=release tidefs_release_cut={phase}',
                 cut_when=(marker, 'M2:mixed-release-synced'),
                 expect=common[:-1] + ('M2:mixed-release-held',) + tuple(
                     f'M2:release-victim-births /dev/vd{name} ' for name in ('ab' if peers else 'a')),
                 forbid=('M2:mixed-release-inventory ', 'M2:release-pressure-new synced'))
            for member, want in zip((disk, *peers), (generations, (2, 2))):
                with member.open('rb') as image:
                    observed = []
                    for offset in (274432, 278528):
                        image.seek(offset)
                        magic, generation = struct.unpack('<8sQ', image.read(16))
                        if magic != b'TFRAWSEL':
                            raise RuntimeError(f'{phase}: {member.name} missing raw inventory selector at {offset}')
                        observed.append(generation)
                if tuple(observed) != want:
                    raise RuntimeError(f'{phase}: {member.name} expected selectors {want}, saw {observed}')
                print(f'{phase}: {member.name} selectors {tuple(observed)}', flush=True)
            boot(opts, 'mixed-release-cold:volume-first', disk, members=peers, console=f'release-{phase}-resume',
                 extra_cmdline='tidefs_release_pressure=resume',
                 expect=('M2:mixed-release-cold-exact', 'M2:mixed-release-inventory ',
                         'M2:release-pressure-new synced', 'M2:mixed-clean-export'))
            verify_release_refill((disk, *peers), seen)
            boot(opts, 'mixed-release-cold:volume-first', disk, members=peers, console=f'release-{phase}-verified',
                 extra_cmdline='tidefs_release_pressure=release',
                 expect=('M2:mixed-release-cold-exact', 'M2:mixed-clean-export'))
        return
    control = disposable('retain')
    peers = (disposable('retain-b'),) if opts.mixed_release_mirror else ()
    boot(opts, mode, control, members=peers, console='release-retain',
         extra_cmdline='tidefs_release_pressure=retain',
         cut_when=('M2:release-pressure-new ENOSPC',), expect=common,
         forbid=('M2:mixed-release-held', 'M2:release-pressure-new synced'))
    disk = disposable('release')
    peers = (disposable('release-b'),) if opts.mixed_release_mirror else ()
    cmdline = 'tidefs_release_pressure=release'
    markers = tuple(f'M2:release-victim-births /dev/vd{name} '
                    for name in ('ab' if peers else 'a'))
    seen = boot(opts, mode, disk, members=peers, console='release-live', extra_cmdline=cmdline,
                cut_when=('M2:mixed-release-live-exact',),
                expect=common + markers + ('M2:mixed-release-held', 'M2:mixed-release-inventory ',
                                            'M2:release-pressure-new synced'))
    verify_release_refill((disk, *peers), seen)
    boot(opts, 'mixed-release-cold:volume-first', disk, members=peers, extra_cmdline=cmdline,
         expect=('M2:mixed-release-cold-exact', 'M2:mixed-clean-export'))


def report_mixed_sync(writes, cold):
    def fields(lines, name):
        prefix = f'M2:mixed-{name} '
        row, = [line[len(prefix):] for line in lines if line.startswith(prefix)]
        return tuple(map(int, row.split()))

    start, overlap = fields(writes, 'start')
    exported, = fields(writes, 'exported')
    imported, = fields(cold, 'import-start')
    verified, = fields(cold, 'first-read')
    if not (1 <= overlap <= 1536 and 0 < start < exported and 0 < imported < verified):
        raise RuntimeError('invalid clean mirror timing or overlap')
    streams = {name: fields(writes, f'{name}-sync') for name in ('volume', 'file')}
    for name, expected in (('volume', 12289), ('file', 1536)):
        count, first, last, p95, gap = streams[name]
        if not (count == expected and start <= first < last < exported
                and 0 < p95 <= gap <= last - start and p95 <= last - first):
            raise RuntimeError(f'invalid {name} sync timing: {streams[name]}')
    if max(s[1] for s in streams.values()) >= min(s[2] for s in streams.values()):
        raise RuntimeError('no overlapping file and volume sync intervals')
    tail_count, tail_write, tail_sync = fields(writes, 'volume-tail')
    tail = max(0, streams['volume'][2] - streams['file'][2])
    if not (0 <= tail_count <= streams['volume'][0] and bool(tail_count) == bool(tail)
            and tail_write >= 0 and tail_sync >= 0 and tail_write + tail_sync <= tail):
        raise RuntimeError('invalid volume timing after the last file sync')
    other = tail - tail_write - tail_sync
    result = dict(volume_tail_count=tail_count, volume_tail_ms=tail / 1e6,
                  volume_tail_write_ms=tail_write / 1e6, volume_tail_sync_ms=tail_sync / 1e6,
                  volume_tail_other_ms=other / 1e6)
    print(f'after last file sync: {tail_count} volume replies, {tail / 1e6:.3f} ms total, '
          f'{tail_write / 1e6:.3f} ms write, {tail_sync / 1e6:.3f} ms sync, {other / 1e6:.3f} ms other')
    for name, (count, first, last, p95, gap) in streams.items():
        rate = count * 1e9 / (last - start)
        result[f'{name}_writes_per_s'] = rate
        result[f'{name}_p95_ms'] = p95 / 1e6
        print(f'{name}: {rate:.3f} writes/s, p95 {p95 / 1e6:.3f} ms, longest gap {gap / 1e6:.3f} ms')
    finish = max(s[2] for s in streams.values())
    total = sum(s[0] for s in streams.values())
    result.update(export_writes_per_s=total * 1e9 / (exported - start),
                  drain_ms=(exported - finish) / 1e6, import_ms=(verified - imported) / 1e6)
    print(f'joint {(finish - start) / 1e9:.6f} s, drain {(exported - finish) / 1e6:.3f} ms, '
          f'{total * 1e9 / (exported - start):.3f} writes/s through export, '
          f'import through verified file read {(verified - imported) / 1e6:.3f} ms')
    return result


def sustained_inventory_cut(opts, disk, peer, phase):
    marker = {'before': 'M2:sustained-before-inventory ',
              'first': 'M2:sustained-first-inventory-synced '}[phase]
    seen = boot(opts, 'mixed-sustained-write:concurrent', disk, members=(peer,),
                cut_when=(marker,), extra_cmdline=f'tidefs_sustained_inventory_cut={phase}')
    line, = (line for line in seen if line.startswith(marker))
    fields = dict(field.split('=') for field in line.split()[1:])
    generation, first = int(fields['generation']), int(fields['offset'])
    if first not in (274432, 278528):
        raise RuntimeError(f'invalid first inventory selector: {first}')
    for member in (disk, peer):
        with member.open('rb') as image:
            entries = []
            for offset in (274432, 278528):
                image.seek(offset)
                magic, observed, tip = struct.unpack('<8sQQ', image.read(24))
                image.seek(tip)
                descriptor = image.read(80)
                size = struct.unpack_from('<Q', descriptor, 72)[0]
                selected = member == disk and offset == first and phase == 'first'
                if (magic != b'TFRAWSEL' or descriptor[:8] != b'TFRAWDES' or
                        bool(size) != selected or (member == disk and observed != generation - int(not selected))):
                    raise RuntimeError(f'{member.name}: unexpected selection at {offset}: {observed=} {size=}')
                entries.append((observed, tip))
            if not (member == disk and phase == 'first') and entries[0] != entries[1]:
                raise RuntimeError(f'{member.name}: predecessor selectors disagree: {entries}')
            print(f'M2-host: {member.name} inventory cut selectors {entries}', flush=True)
    counts = []
    for edge in ('acked', 'issued'):
        prefix = f'M2:sustained-inventory-{edge} '
        indexes = [int(line[len(prefix):]) for line in seen if line.startswith(prefix)]
        if indexes != list(range(len(indexes))):
            raise RuntimeError(f'incomplete {edge} volume/file trace at first inventory')
        counts.append(len(indexes))
    acked, issued = counts
    print(f'M2-host: {phase} at {acked=} {issued=}', flush=True)
    boot(opts, 'mixed-sustained-cold:concurrent', disk, members=(peer,),
         expect=('M2:mixed-inventory-prefix-exact', 'M2:mixed-sustained-cold-exact'),
         extra_cmdline=f'tidefs_inventory_prefix={acked}:{issued}')




def verify_one_member_reclaim_batch(first, peer, offset, birth, page_key):
    # The guest synced and read back this append before stopping. Verify
    # the stopped pair: a hook on the second writer is not evidence that
    # the first member lacks the same batch. The peers may use different
    # record offsets and sequence numbers, so compare keys and payloads.
    with first.open('rb') as image, mmap.mmap(image.fileno(), 0, access=mmap.ACCESS_READ) as raw:
        records = []
        for seq in range(birth, birth + 4):
            header = raw[offset:offset + 96]
            if len(header) != 96 or header[:16] != b'VLOSREC1\x03\0\x01\0\x60\0\0\0':
                raise RuntimeError(f'{first}: expected an ordinary reclaim batch record at {offset}')
            actual, length = struct.unpack_from('<QQ', header, 16)
            end = offset + 96 + length + 128
            if actual != seq or end > len(raw) or raw[end - 128:end - 120] != b'VLOSEND2':
                raise RuntimeError(f'{first}: invalid reclaim batch record at {offset}')
            records.append((header[56:88], raw[offset + 96:end - 128]))
            offset = end
    if records[0][0] != page_key or not records[2][1].startswith(b'VLFSRQI1'):
        raise RuntimeError(f'{first}: reclaim batch does not contain the observed page and index')
    for (key, _), (receipt_key, receipt) in zip(records[::2], records[1::2]):
        if not receipt_key.startswith(b'TFSPRCPT') or receipt[:40] != b'TFSPRC3\0' + key:
            raise RuntimeError(f'{first}: reclaim batch receipt does not identify its dependency')
    with peer.open('rb') as image, mmap.mmap(image.fileno(), 0, access=mmap.ACCESS_READ) as raw:
        for key, payload in records:
            at = raw.find(key)
            while at != -1:
                if (at >= 56 and raw[at - 56:at - 48] == b'VLOSREC1'
                        and raw[at + 40:at + 40 + len(payload)] == payload):
                    raise RuntimeError(f'{peer}: reclaim cut peer contains exact record {key.hex()}')
                at = raw.find(key, at + 1)


def sustained_reclaim_page_cut(opts):
    for first in ('a', 'b'):
        members = tuple(opts.artifacts / f'reclaim-{first}-{name}.raw' for name in ('a', 'b'))
        for member in members:
            with member.open('xb') as image:
                os.posix_fallocate(image.fileno(), 0, 64 << 20)
        disk, peer = members
        marker = 'M2:reclaim-page-first-member-synced '
        seen = boot(opts, 'mixed-sustained-write:reclaim-cut', disk, members=(peer,),
                    cut_when=(marker,), console=f'reclaim-{first}-cut',
                    extra_cmdline=f'tidefs_sustained_reclaim_cut=1 tidefs_reclaim_first={first}')
        keys = [line.split()[1] for line in seen if line.startswith('M2:reclaim-page-key ')]
        cuts = [line[len(marker):] for line in seen if line.startswith(marker)]
        if len(keys) != 1 or not re.fullmatch(r'[0-9a-f]{64}', keys[0]) or len(cuts) != 1:
            raise RuntimeError(f'invalid reclaim page cut marker: {keys=} {cuts=}')
        match = re.fullmatch(r'offset=(\d+) generation=(\d+)', cuts[0])
        if match is None:
            raise RuntimeError(f'invalid reclaim page offset or record birth: {cuts[0]}')
        offset, birth = map(int, match.groups())
        counts = []
        for edge in ('acked', 'issued'):
            prefix = f'M2:sustained-inventory-{edge} '
            indexes = [int(line[len(prefix):]) for line in seen if line.startswith(prefix)]
            if indexes != list(range(len(indexes))):
                raise RuntimeError(f'incomplete {edge} trace at reclaim page cut')
            counts.append(len(indexes))
        acked, issued = counts
        if issued > 2048 or issued not in (acked, acked + 1):
            raise RuntimeError(f'invalid mounted prefix at reclaim page cut: {acked=} {issued=}')
        cuts = tuple(member.with_suffix('.cut.raw') for member in members)
        for member, frozen in zip(members, cuts):
            shutil.copyfile(member, frozen)
        first_image, peer_image = cuts if first == 'a' else cuts[::-1]
        verify_one_member_reclaim_batch(first_image, peer_image, offset, birth, bytes.fromhex(keys[0]))
        print(f'M2-host: reclaim page first={first} page={keys[0]} {acked=} {issued=}', flush=True)
        # The same acknowledged prefix must be readable in a fresh guest
        # after clean export, without issuing any of the writes again.
        exact = ('M2:reclaim-page-prefix-exact', 'M2:reclaim-page-new-root-exact',
                 'M2:reclaim-page-clean-export')
        for phase, prefix in (('retry', acked), ('final', issued)):
            expect = exact + (f'M2:reclaim-page-retry-acked {acked}',) if prefix < issued else exact
            forbid = ('M2:reclaim-page-background-fenced',)
            if prefix == issued:
                forbid += ('M2:reclaim-page-retry-acked ',)
            boot(opts, f'mixed-sustained-cold:reclaim-{phase}', disk, members=(peer,),
                 expect=expect, forbid=forbid, console=f'reclaim-{first}-{phase}',
                 extra_cmdline=f'tidefs_reclaim_prefix={prefix}:{issued}')

def mixed_sustained(opts):
    if opts.mixed_sustained_reclaim_page_cut:
        return sustained_reclaim_page_cut(opts)
    names = ('mirror-a.raw', 'mirror-b.raw') if opts.mixed_sustained_mirror else ('singleton.raw',)
    disk, *peers = (opts.artifacts / name for name in names)
    for member in (disk, *peers):
        with member.open('xb') as image:
            if opts.mixed_sustained_mirror_64m:
                os.posix_fallocate(image.fileno(), 0, 64 << 20)
            else:
                image.truncate(16 << 20)
    if opts.mixed_sustained_inventory_cut:
        return sustained_inventory_cut(opts, disk, peers[0], opts.mixed_sustained_inventory_cut)
    profile = opts.mixed_sustained
    marker = {'long': 'M2:mixed-sustained-ack 65536 8192',
              'short': 'M2:mixed-sustained-ack 12288 1536',
              'concurrent': 'M2:mixed-concurrent-ack 12289 1536 synced overlap=',
              'concurrent-refusal': 'M2:mixed-overwrite-refused '}.get(profile)
    pinned = ('M2:mixed-release-scrub-paused ',) if opts.mixed_sustained_pinned else ()
    if pinned and profile != 'concurrent-refusal':
        pinned += ('M2:sustained-pinned-allocated ',)
    if pinned and opts.mixed_sustained_mirror and profile == 'concurrent':
        pinned += ('M2:mixed-sustained-pinned-inventories ',)
    scrub = ('M2:mixed-release-scrub-exact',)
    hold_to_cut = opts.mixed_sustained_pinned == 'cut'
    seen = boot(opts, f'mixed-sustained-write:{profile}', disk, members=peers,
                cut_when=(marker,) if marker else (),
                expect=pinned + (scrub if opts.mixed_sustained_pinned == 'resume' else ()),
                forbid=scrub if hold_to_cut else (),
                extra_cmdline='tidefs_pinned_to_cut=1' if hold_to_cut else '')
    if profile == 'concurrent':
        overlap = next(line[len(marker):] for line in seen if line.startswith(marker))
        if not overlap.isdecimal() or not 1 <= int(overlap) <= 1536:
            raise RuntimeError(f'invalid file and volume overlap: {overlap!r}')
    # An early refusal can leave only sealed spans. Still check the
    # acknowledged prefixes on the next boot; do not credit it as reuse.
    inspect = selected_span if profile == 'concurrent-refusal' else verify_inventory_selectors
    for member in (disk, *peers):
        generation, _, size = inspect(member)
        print(f'M2:mixed-sustained-selector {generation} inventory_bytes={size}', flush=True)
    cold_args = ''
    expected = ('M2:mixed-sustained-cold-exact',)
    if profile == 'concurrent-refusal':
        refusal = next(line[len(marker):] for line in seen if line.startswith(marker))
        match = re.fullmatch(r'([1-9][0-9]*) ([1-9][0-9]*) ([01]) ([01])', refusal)
        if not match:
            raise RuntimeError(f'invalid refused overwrite marker: {refusal!r}')
        volume, files, volume_refused, file_refused = map(int, match.groups())
        if not (volume < 8192 and files <= 1536 and (volume_refused or file_refused)):
            raise RuntimeError(f'invalid acknowledged overwrite prefix: {refusal!r}')
        cold_args = f'tidefs_refused_prefix={volume}:{files}'
        expected = ('M2:mixed-refused-prefix-exact', *expected)
    if opts.mixed_sustained_survivor:
        for original in (disk, *peers):
            survivor = original.with_suffix('.survivor.raw')
            replacement = original.with_suffix('.replacement.raw')
            shutil.copyfile(original, survivor)
            with survivor.open('rb') as image:
                before = hashlib.file_digest(image, 'sha256').digest()
            with replacement.open('xb') as image:
                os.posix_fallocate(image.fileno(), 0, original.stat().st_size)
            boot(opts, 'mixed-sustained-rebuild:concurrent', survivor, members=(replacement,),
                 expect=('M2:mixed-sustained-survivor-exact',),
                 extra_cmdline='tidefs_sustained_survivor=inspect',
                 console=f'{original.stem}-inspect')
            with survivor.open('rb') as image:
                if hashlib.file_digest(image, 'sha256').digest() != before:
                    raise RuntimeError(f'{original.name}: read-only inspection changed the survivor')
            boot(opts, 'mixed-sustained-rebuild:concurrent', survivor, members=(replacement,),
                 expect=('M2:mixed-sustained-survivor-rebuilt',),
                 console=f'{original.stem}-rebuild')
            boot(opts, 'mixed-sustained-cold:concurrent', survivor, members=(replacement,),
                 expect=expected, console=f'{original.stem}-rebuilt-cold')
        return
    cold = boot(opts, f'mixed-sustained-cold:{profile}', disk, members=peers,
                expect=expected, extra_cmdline=cold_args)
    if profile == 'clean':
        report_mixed_sync(seen, cold)


def ordinary_ublk_prefix(opts):
    disk = opts.artifacts / 'singleton.raw'
    with disk.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'mixed-seed:volume-first', disk, cut_when=('M2:mixed-file-volume-acked',))
    copies = {arm: opts.artifacts / (arm + '.raw') for arm in ('first', 'second', 'readback')}
    for member in copies.values():
        shutil.copyfile(disk, member)
    markers = {'first': 'ublk-shared-before-first-selector',
               'second': 'ublk-shared-before-second-selector',
               'readback': 'ublk-shared-joint-selector-readback'}
    normal_a, normal_b, witness = 282624, 286720, 290816
    selected = {}
    for arm, member in copies.items():
        seen = boot(opts, 'mixed-interrupt:volume-first', member,
                    extra_cmdline=f'tidefs_ublk_prefix_cut={arm}', console=f'mixed-cut-{arm}',
                    cut_when=('M2:ublk-shared-prefix-warm-acked', 'M2:mixed-sync-issued',
                              'M2:ublk-prepared-root-read-once ', f'M2:{markers[arm]} '),
                    forbid=('M2:mixed-unexpected-ack',))
        line, = (line for line in seen if line.startswith(f'M2:{markers[arm]} '))
        generation = int(line.rsplit('generation=', 1)[1])
        with member.open('r+b') as raw:
            a, b, w = [os.pread(raw.fileno(), RAW_CHOICE_BYTES, offset) for offset in (normal_a, normal_b, witness)]
            if any(len(copy) != RAW_CHOICE_BYTES or not any(copy[8:16]) for copy in (a, b, w)):
                raise RuntimeError(f'{arm}: missing receipt selector')
            if int.from_bytes(w[:8], 'little') != generation:
                raise RuntimeError(f'{arm}: witness generation differs from the intended cut')
            normals = (a, b)
            new = normals.count(w)
            # The first write is visible in the guest before the second
            # starts, but no selecting barrier protects it yet. Inspect
            # what actually survived QEMU rather than adding a test sync.
            if new not in {'first': (0,), 'second': (0, 1), 'readback': (2,)}[arm] or any(
                copy != w and int.from_bytes(copy[:8], 'little') != generation - 1 for copy in normals
            ) or (new == 0 and a != b) or (arm == 'second' and normals[(generation & 1) ^ 1] == w):
                raise RuntimeError(f'{arm}: staged and selected choices disagree with the cut')
            selected[arm] = bool(new)
            print(f'M2:ublk-shared-cut-normal-copies {arm} {new}', flush=True)
            if arm == 'readback':
                for offset in (normal_a, normal_b):
                    if os.pwrite(raw.fileno(), bytes(RAW_CHOICE_BYTES), offset) != RAW_CHOICE_BYTES:
                        raise RuntimeError('short selector erasure')
                os.fsync(raw.fileno())
                print('M2:ublk-shared-witness-only-after-erasing-normal-pair', flush=True)
    for arm, member in copies.items():
        state = 'selected' if selected[arm] else 'advance'
        boot(opts, f'mixed-{state}:volume-first', member, console=f'mixed-recover-{arm}',
             expect=('M2:mixed-recovered-and-advanced', 'M2:mixed-clean-export'))
    boot(opts, 'mixed-final:volume-first', copies['first'],
         expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))


def mixed_export(opts):
    disk = opts.artifacts / 'singleton.raw'
    with disk.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'mixed-busy-export:volume-first', disk,
         expect=('M2:mixed-export-refused-with-carriers-live',
                 'M2:mixed-disconnect-held-descriptor-synced', 'M2:mixed-clean-export'))
    boot(opts, 'mixed-final:volume-first', disk,
         expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))


def raw_span_cold_repair(opts):
    disk = opts.artifacts / 'singleton.raw'
    with disk.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'volume-fence-span-seed', disk, expect=('M2:ublk-receipt-witness-seed',))
    boot(opts, 'volume-fence-witness-write', disk, cut_when=('M2:ublk-receipt-witness-acked',))
    with disk.open('r+b') as image:
        image.seek(274432)
        before = image.read(88)
        image.seek(278528)
        if not before.startswith(b'TFRAWSEL') or image.read(88) != before:
            raise RuntimeError('raw span repair fixture needs two exact selectors')
        image.seek(274432)
        image.write(bytes(88))
    healthy = opts.artifacts / 'one-copy.raw'
    sync_loss = opts.artifacts / 'sync-loss.raw'
    shutil.copyfile(disk, healthy)
    shutil.copyfile(disk, sync_loss)
    boot(opts, 'volume-fence-span-repair-lost', disk,
         cut_when=('M2:ublk-span-repair-survivor-erased', 'M2:ublk-span-repair-lost-checked'),
         forbid=('M2:ublk-span-repair-recreated-witness',))
    with disk.open('rb') as image:
        before_refusal = hashlib.file_digest(image, 'sha256').digest()
    boot(opts, 'volume-fence-span-repair-refuse', disk,
         expect=('M2:ublk-no-span-witness-refused',))
    with disk.open('rb') as image:
        if hashlib.file_digest(image, 'sha256').digest() != before_refusal:
            raise RuntimeError('cold refusal changed the member')
    boot(opts, 'volume-fence-span-repair-sync-loss', sync_loss,
         cut_when=('M2:ublk-span-repair-survivor-lost-at-sync ',
                   'M2:ublk-span-repair-sync-loss-checked'))
    with sync_loss.open('rb') as image:
        image.seek(274432)
        repaired = image.read(88)
        image.seek(278528)
        if repaired != before or image.read(88) != bytes(88):
            raise RuntimeError('span repair sync loss changed the final witness')
    boot(opts, 'volume-fence-witness-cold-span', sync_loss,
         expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))
    boot(opts, 'volume-fence-span-repair-one', healthy,
         cut_when=('M2:ublk-span-repair-one-copy-exact', 'M2:ublk-span-repair-one-checked'))
    boot(opts, 'volume-fence-witness-cold-span-repaired', healthy,
         expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))


def raw_receipt_cold_repair(opts):
    disk = opts.artifacts / 'singleton.raw'
    with disk.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'volume-fence-span-seed', disk, expect=('M2:ublk-receipt-witness-seed',))
    boot(opts, 'volume-fence-witness-write', disk, cut_when=('M2:ublk-receipt-witness-acked',))
    base, stride, size = 282624, 4096, RAW_CHOICE_BYTES
    with disk.open('r+b') as image:
        image.seek(base)
        before = image.read(size)
        image.seek(base + stride)
        generation, receipt = struct.unpack('<QQ', before[:16])
        if not generation or not receipt or image.read(size) != before:
            raise RuntimeError('raw receipt repair fixture needs two exact selected receipts')
        erased = base + ((generation + 1) & 1) * stride
        survivor = base + ((erased - base) ^ stride)
        image.seek(erased)
        image.write(bytes(size))
    healthy = opts.artifacts / 'one-copy.raw'
    shutil.copyfile(disk, healthy)
    clean_loss = opts.artifacts / 'clean-loss.raw'
    clean_healthy = opts.artifacts / 'clean-one-copy.raw'
    shutil.copyfile(disk, clean_loss)
    shutil.copyfile(disk, clean_healthy)
    marker = f'M2:ublk-receipt-repair-survivor-lost-at-sync offset={survivor} generation={generation}'
    for image_path, arm, lost in [(clean_loss, 'sync-loss', True), (clean_healthy, 'one', False)]:
        boot(opts, f'volume-fence-receipt-repair-clean-{arm}', image_path,
             cut_when=(*((marker,) if lost else ()), f'M2:ublk-receipt-repair-clean-{arm}-checked'))
        with image_path.open('rb') as image:
            image.seek(erased)
            repaired = image.read(size)
            image.seek(survivor)
            if repaired != before or image.read(size) != (bytes(size) if lost else before):
                raise RuntimeError(f'clean receipt repair {arm} changed the expected witnesses')
        boot(opts, 'volume-fence-witness-cold-receipt-repair-hole', image_path,
             console=f'volume-fence-receipt-repair-clean-{arm}-cold',
             expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))
    boot(opts, 'volume-fence-receipt-repair-sync-loss', disk,
         cut_when=(marker, 'M2:ublk-receipt-repair-sync-loss-checked'))
    with disk.open('rb') as image:
        image.seek(erased)
        repaired = image.read(size)
        image.seek(survivor)
        if repaired != before or image.read(size) != bytes(size):
            raise RuntimeError('receipt repair sync loss changed the final witness')
    boot(opts, 'volume-fence-witness-cold-receipt-repair-hole', disk,
         expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))
    boot(opts, 'volume-fence-receipt-repair-one', healthy,
         cut_when=('M2:ublk-receipt-repair-one-checked',))
    boot(opts, 'volume-fence-witness-cold-receipt-repaired', healthy,
         expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))


def ordinary_ublk_fence(opts):
    if opts.standalone_export in ('retired', 'retired-short', 'retired-rollback-sync'):
        disk = opts.artifacts / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        markers = ('M2:ublk-retired-before-label-export ',)
        if opts.standalone_export != 'retired':
            markers = ('M2:ublk-retired-short-label-write ', 'M2:ublk-retired-short-label-matches')
        if opts.standalone_export == 'retired-rollback-sync':
            markers += ('M2:ublk-retired-label-rollback-sync-failed ', 'M2:ublk-retired-label-rollback-unconfirmed')
        boot(opts, f'volume-fence-{opts.standalone_export}-reopen', disk,
             expect=(*markers, 'M2:ublk-retired-export-failed', 'M2:ublk-retired-reopened-exact'),
             forbid=('M2:ublk-retired-export-unexpected-success', 'M2:ublk-retired-short-label-changed'))
        boot(opts, 'volume-fence-retired-cold', disk, expect=('M2:ublk-retired-cold-exact',))
        return
    if opts.raw_receipt_cold_repair:
        raw_receipt_cold_repair(opts)
        return
    if opts.raw_receipt_final_witness:
        disk = opts.artifacts / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'volume-fence-span-seed', disk,
             expect=('M2:ublk-receipt-witness-seed',))
        observed = boot(opts, 'volume-fence-witness-final-pair', disk,
                        cut_when=('M2:ublk-receipt-first-copy-lost-at-final-sync ',
                                  'M2:ublk-receipt-final-pair-fenced'))
        marker, = [line for line in observed
                   if line.startswith('M2:ublk-receipt-first-copy-lost-at-final-sync ')]
        # The target slot stays erased; the other slot must still carry the
        # exact successor generation reported at the cut, not a later retry.
        first_offset, generation = (int(field.split('=', 1)[1]) for field in marker.split()[1:])
        if first_offset not in (282624, 286720):
            raise RuntimeError(f'unexpected receipt offset {first_offset}')
        with disk.open('rb') as image:
            image.seek(first_offset)
            if image.read(RAW_CHOICE_BYTES) != bytes(RAW_CHOICE_BYTES):
                raise RuntimeError('the erased receipt copy was rewritten')
            image.seek(282624 if first_offset == 286720 else 286720)
            if int.from_bytes(image.read(8), 'little') != generation:
                raise RuntimeError('the surviving receipt copy did not retain the cut generation')
        boot(opts, 'volume-fence-witness-cold-final-pair', disk,
             expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))
        return
    if opts.raw_span_final_witness:
        disk = opts.artifacts / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'volume-fence-span-seed', disk,
             expect=('M2:ublk-receipt-witness-seed',))
        marker = 'M2:ublk-span-first-copy-lost-at-final-sync '
        observed = boot(opts, 'volume-fence-span-final-pair', disk,
                        cut_when=(marker, 'M2:ublk-span-final-pair-fenced'),
                        forbid=('M2:ublk-span-final-pair-unexpected-ack',))
        line, = [line for line in observed if line.startswith(marker)]
        offset, generation = (int(field.split('=', 1)[1]) for field in line.split()[1:])
        base, stride = 274432, 4096
        if offset != base + (generation & 1) * stride:
            raise RuntimeError(f'unexpected first span selector offset {offset}')
        with disk.open('rb') as image:
            image.seek(offset)
            if image.read(88) != bytes(88):
                raise RuntimeError('the erased span copy was rewritten')
            image.seek(base + ((offset - base) ^ stride))
            copy = image.read(88)
            if copy[:8] != b'TFRAWSEL' or int.from_bytes(copy[8:16], 'little') != generation:
                raise RuntimeError('the surviving span copy did not retain the cut generation')
        boot(opts, 'volume-fence-witness-cold-span', disk,
             expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))
        return
    if opts.raw_span_cold_repair:
        raw_span_cold_repair(opts)
        return
    if opts.raw_span_mate_fence:
        kind = opts.raw_span_mate_fence
        disk = opts.artifacts / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate((16 if kind == 'inventory' else 128) << 20)
        boot(opts, 'volume-fence-span-seed', disk, expect=('M2:ublk-receipt-witness-seed',))
        boot(opts, f'volume-fence-span-live-{kind}', disk,
             cut_when=('M2:ublk-span-live-mate-erased', 'M2:ublk-span-live-mate-fenced'),
             forbid=('M2:ublk-span-live-mate-unexpected-advance',))
        boot(opts, 'volume-fence-witness-cold-span', disk,
             expect=('M2:ublk-receipt-witness-live-exact', 'M2:ublk-receipt-witness-snapshot-exact'))
        return
    if opts.raw_inventory_fence:
        disk = opts.artifacts / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(16 << 20)
        if metadata := opts.raw_inventory_metadata_fence:
            marker = 'M2:raw-inventory-selected-metadata-damaged '
            seen = boot(opts, f'volume-fence-inventory-metadata-{metadata}', disk,
                        cut_when=(marker, 'M2:raw-inventory-fence-refused'),
                        forbid=('M2:ublk-owner-fence-unexpected-success',))
            fields = next(line for line in seen if line.startswith(marker)).split()
            offset, epoch = (int(field.split('=')[1]) for field in fields[1:])
            with disk.open('rb') as image:
                for slot in (274432, 278528):
                    image.seek(slot)
                    magic, selected, descriptor = struct.unpack('<8sQQ', image.read(24))
                    if (magic, selected) != (b'TFRAWSEL', epoch):
                        raise RuntimeError('fenced owner selected a new inventory')
                    if (metadata != 'receipt-body'
                            and offset != descriptor + (4096 if metadata == 'inventory' else 0)):
                        raise RuntimeError('fault did not target the selected span')
                if metadata == 'receipt-body':
                    image.seek(offset - 96)
                    header = image.read(96)
                    birth = struct.unpack_from('<Q', header, 16)[0]
                    image.seek(282624)
                    choice = image.read(RAW_CHOICE_BYTES)
                    image.seek(286720)
                    if (header[:8] != b'VLOSREC1' or header[56:64] != b'TFSPRCPT' or not birth
                            or struct.unpack_from('<Q', choice, 8)[0] != birth
                            or image.read(RAW_CHOICE_BYTES) != choice):
                        raise RuntimeError('receipt damage did not target the agreed selection')
            with disk.open('rb') as image:
                before = hashlib.file_digest(image, 'sha256').digest()
            mode = 'selected-receipt-body' if metadata == 'receipt-body' else 'selected-metadata'
            boot(opts, f'volume-fence-{mode}-refuse', disk,
                 expect=('M2:raw-inventory-selected-metadata-cold-refused',))
            with disk.open('r+b') as image:
                if hashlib.file_digest(image, 'sha256').digest() != before:
                    raise RuntimeError('cold refusal changed the member')
                image.seek(offset)
                original = image.read(1)[0] ^ 1
                image.seek(offset)
                image.write(bytes([original]))
                image.flush()
                os.fsync(image.fileno())
            for step in ('recover', 'verify'):
                boot(opts, f'volume-fence-selected-metadata-{step}', disk,
                     expect=(f'M2:raw-inventory-selected-metadata-{step}-exact',))
            return
        receipt = opts.raw_inventory_receipt_fence
        mode = 'inventory-receipt-inject' if receipt else 'inventory-inject'
        fault = 'receipt-copy-replaced' if receipt else 'selector-injected'
        marker = f'M2:raw-inventory-{fault} '
        seen = boot(opts, f'volume-fence-{mode}', disk,
                    cut_when=(marker, 'M2:raw-inventory-fence-refused'),
                    forbid=('M2:ublk-owner-fence-unexpected-success',))
        if receipt:
            epoch = int(next(line for line in seen if line.startswith(marker)).split('generation=')[1])
            with disk.open('rb') as image:
                for offset in (274432, 278528):
                    image.seek(offset)
                    magic, selected = struct.unpack('<8sQ', image.read(16))
                    if (magic, selected) != (b'TFRAWSEL', epoch):
                        raise RuntimeError('fenced owner selected a new inventory')
                choices = []
                for offset in (282624, 286720):
                    image.seek(offset)
                    choices.append(struct.unpack('<Q', image.read(8))[0])
                if choices[0] + 1 != choices[1]:
                    raise RuntimeError('live checkpoint repaired or rewrote the differing receipt copy')
            for step in ('recover', 'verify'):
                boot(opts, f'volume-fence-inventory-receipt-{step}', disk,
                     expect=(f'M2:raw-inventory-receipt-{step}-exact',))
            return
        boot(opts, 'volume-fence-inventory-recover', disk,
             expect=('M2:standalone-signal-busy-live', 'M2:standalone-signal-drained'),
             forbid=('M2:standalone-signal-busy-export-admitted',))
        boot(opts, 'volume-fence-inventory-verify', disk,
             expect=('M2:raw-inventory-fence-reopened',))
        return
    disk = opts.artifacts / 'singleton.raw'
    with disk.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'volume-fence-inject', disk,
         cut_when=('M2:resize-selection-sync-injected ', 'M2:ublk-owner-fence-refused'),
         forbid=('M2:owner-fence-unexpected-success',))
    boot(opts, 'volume-fence-recover', disk,
         expect=('M2:ublk-owner-fence-recovered', 'M2:resize-selected-geometry-exact'))
    boot(opts, 'volume-fence-verify', disk, expect=('M2:ublk-owner-fence-reopened',))
    boot(opts, 'volume-fence-same-boot', disk,
         expect=('M2:ublk-orphan-mount-refused', 'M2:ublk-orphan-recovered-and-exported'),
         forbid=('M2:ublk-orphan-mount-admitted',))
    fs_disk = opts.artifacts / 'fuse-singleton.raw'
    with fs_disk.open('xb') as image:
        image.truncate(128 << 20)
    boot(opts, 'volume-fence-fuse-inject', fs_disk,
         cut_when=('M2:resize-selection-sync-injected ', 'M2:fuse-owner-status-fenced'),
         forbid=('M2:owner-fence-unexpected-success',))
    boot(opts, 'volume-fence-fuse-recover', fs_disk,
         expect=('M2:fuse-owner-status-reopened-exact', 'M2:resize-selected-geometry-exact'))
    if opts.standalone_export == 'busy':
        boot(opts, 'volume-fence-busy-export', disk,
             expect=('M2:ublk-busy-export-refused', 'M2:ublk-busy-export-closed'),
             forbid=('M2:ublk-busy-export-admitted',))


def mixed_mirror(opts):
    for order in ('file-first', 'volume-first'):
        names = {None: 'ab', '2+1': 'abc', '3+1': 'abcd'}[opts.mixed_erasure]
        roster = [opts.artifacts / f'{order}-{name}.raw' for name in names]
        a, b = roster[:2]
        for path in roster:
            with path.open('xb') as image:
                image.truncate(128 << 20)
        boot(opts, 'mixed-seed:' + order, a, members=roster[1:], cut_when=('M2:mixed-file-volume-acked',))
        marker = {
            None: 'M2:mixed-root-shard-durable ',
            'prepare': 'M2:mixed-all-prepared-before-selector ',
            'select': 'M2:mixed-first-member-selected ',
        }[opts.mixed_receipt]
        witness = ('M2:mixed-mirror-both-pairs-synced ',) if opts.require_mirror_batch else ()
        if opts.mirror_prepare_workers == 0:
            witness += ('M2:mixed-mirror-one-prepare-thread ',)
        elif opts.mirror_prepare_workers == 1 and order == 'volume-first':
            # This order reaches the bounded shared ublk checkpoint.
            # The FUSE-first path can finish both prepares inline.
            witness += ('M2:mixed-mirror-two-prepare-threads ',)
        lines = boot(opts, 'mixed-interrupt:' + order, a, members=roster[1:],
                     cut_when=('M2:mixed-sync-issued', *witness, marker),
                     forbid=('M2:mixed-unexpected-ack',))
        if opts.standalone_target_probe and order == 'volume-first':
            before = []
            for path in roster:
                with path.open('rb') as member:
                    before.append(hashlib.file_digest(member, 'sha256').digest())
            boot(opts, 'mixed-target-refuse:' + order, a, members=roster[1:],
                 expect=('M2:standalone-missing-target-refused',))
            for path, digest in zip(roster, before):
                with path.open('rb') as member:
                    observed = hashlib.file_digest(member, 'sha256').digest()
                if observed != digest:
                    raise RuntimeError(f'missing standalone target changed {path.name}')
            boot(opts, 'mixed-target-recover:' + order, a, members=roster[1:],
                 expect=('M2:standalone-valid-target-exact',
                         'M2:standalone-valid-target-recovered'))

        if opts.mixed_receipt_witness and order == 'volume-first':
            # Both normal selectors must have written the new choice before
            # the first selecting sync returned. The other member was held
            # before its own activation. Simulate loss of both normal sectors
            # on A while preserving the separately durable exact witness.
            normal_a, normal_b, witness = 282624, 286720, 290816
            with a.open('r+b') as member:
                observed = [os.pread(member.fileno(), RAW_CHOICE_BYTES, offset)
                            for offset in (normal_a, normal_b, witness)]
                if len(observed[0]) != RAW_CHOICE_BYTES or not all(item == observed[0] for item in observed):
                    raise RuntimeError('the normal pair did not share its selecting barrier')
                generation = int.from_bytes(observed[0][:8], 'little')
                with b.open('rb') as peer:
                    for offset in (normal_a, normal_b):
                        prior = os.pread(peer.fileno(), RAW_CHOICE_BYTES, offset)
                        if not any(prior[8:16]) or int.from_bytes(prior[:8], 'little') != generation - 1:
                            raise RuntimeError('peer did not retain the exact predecessor generation')
                for offset in (normal_a, normal_b):
                    if os.pwrite(member.fileno(), bytes(RAW_CHOICE_BYTES), offset) != RAW_CHOICE_BYTES:
                        raise RuntimeError('short selector erasure')
                os.fsync(member.fileno())
            print('M2:mixed-receipt-witness-only-after-erasing-normal-pair', flush=True)

        if opts.mixed_receipt == 'select' and order == 'file-first':
            # With one member selected, loss of a still-unselected exact
            # prepare must not allow either rollback or successful import.
            marker_line, = [line for line in lines if line.startswith(marker)]
            selected_offset = int(marker_line.split('offset=')[1].split()[0])

            def prepared_record(image, *, birth=None, generation=None):
                prefix = b'TFSPRC3\0'
                cursor = 0
                locations = []
                while (cursor := image.find(prefix, cursor)) != -1:
                    header = image[cursor-96:cursor]
                    if (header[:8] == b'VLOSREC1' and header[15] == 2
                        and header[56:64] == b'TFSPRCPT'
                        and (birth is None or int.from_bytes(header[16:24], 'little') == birth)
                        and (generation is None or int.from_bytes(image[cursor+48:cursor+56], 'little') == generation)):
                        locations.append(cursor)
                    cursor += len(prefix)
                location, = locations
                return location

            with a.open('rb') as member, mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_READ) as media:
                birth = int.from_bytes(media[selected_offset+8:selected_offset+16], 'little')
                selected = prepared_record(media, birth=birth)
                generation = int.from_bytes(media[selected+48:selected+56], 'little')
            with b.open('r+b') as member, mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_WRITE) as media:
                offset = prepared_record(media, generation=generation) + 76
                original = media[offset]
                media[offset] ^= 0x80
                media.flush()
                os.fsync(member.fileno())
                def media_hashes():
                    result = []
                    for path in roster:
                        with path.open('rb') as f:
                            result.append(hashlib.file_digest(f, 'sha256').digest())
                    return result
                damaged = media_hashes()
                boot(opts, 'mixed-refuse:' + order, a, members=roster[1:],
                     expect=('M2:mixed-damaged-prepare-refused',), forbid=('M2:mixed-unexpected-mount',))
                if media_hashes() != damaged:
                    raise RuntimeError('read-only refusal modified a Pool member')
                media[offset] = original
                media.flush()
                os.fsync(member.fileno())
        mode = 'selected' if opts.mixed_receipt == 'select' else 'advance'
        boot(opts, f'mixed-{mode}:' + order, a, members=roster[1:],
             expect=('M2:mixed-recovered-and-advanced', 'M2:mixed-clean-export'))
        boot(opts, 'mixed-final:' + order, a, members=roster[1:],
             expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'kernel', 'busybox'):
        p.add_argument(name, type=lambda s: Path(s).resolve())
    p.add_argument('ublk', nargs='?', type=lambda s: s if s == 'builtin' else Path(s).resolve(),
                   help="matching ublk module file, or 'builtin' for a kernel with BLK_DEV_UBLK=y")
    p.add_argument('artifacts', type=lambda s: Path(s).resolve())
    p.add_argument('--mixed-rename-sync-first', choices=('fuse', 'ublk'),
                   help='hold both writes across rename pressure and sync this descriptor first')
    p.add_argument('--mixed-pressure-mirror', action='store_true',
                   help='run snapshot or named volume administration pressure against a two-member raw mirror')
    modes = p.add_mutually_exclusive_group()
    p.add_argument('--jq', type=lambda s: Path(s).resolve(),
                   help='jq executable for the mirror rebuild guest')
    modes.add_argument('--mirror-rebuild', choices=('blank', 'prefix'),
                       help='cut a Linux guest during a missing-member rebuild')
    p.add_argument('--mixed-release-mirror', action='store_true',
                   help='run mounted release or reuse on two direct raw members')
    p.add_argument('--mixed-release-mirror-cut', action='store_true',
                   help='cut the mirror release after the first member syncs retirement')
    p.add_argument('--mixed-release-oversized', action='store_true',
                   help='with --mixed-release-cursor, release a volume larger than one worker scan')
    p.add_argument('--mixed-release-seal-cut', choices=('before', 'first'),
                   help='cut the singleton large release before or after its first serial selector sync')
    p.add_argument('--mixed-release-scrub', action='store_true',
                   help='with --mixed-release-cursor, hold a scrub pin on the earlier release')
    p.add_argument('--mixed-release-inventory-cut', action='store_true',
                   help='with --mixed-release-reuse, cut before selection and after one selector')
    p.add_argument('--mixed-sustained-mirror', action='store_true',
                   help='run the mixed sustained gate on two direct raw members')
    p.add_argument('--mixed-sustained-mirror-64m', action='store_true',
                   help='preallocate both 64 MiB members for the concurrent mirror cut')
    p.add_argument('--mixed-sustained-survivor', action='store_true',
                   help='rebuild after tight mixed churn from each isolated original mirror member')
    p.add_argument('--mixed-sustained-reclaim-page-cut', action='store_true',
                   help='cut one member after a mounted reclaim page and index append, then retry cold')
    p.add_argument('--mixed-sustained-inventory-cut', choices=('before', 'first'),
                   help='cut the 64 MiB mounted mirror before or after its first inventory selector sync')
    p.add_argument('--mixed-sustained-pinned', choices=('resume', 'cut'),
                   help='with --mixed-sustained short, resume a held scrub after allocation or keep it held until the guest cut')
    modes.add_argument('--external-boot', choices=('stage', 'rehearse'),
                       help='build the physical-bench initramfs, or rehearse its guarded boots in a VM')
    modes.add_argument('--owner-loss', action='store_true',
                       help='prove in-flight operations fail across host owner SIGKILL')
    p.add_argument('--mirror-grant-rebuild', action='store_true',
                   help='with --mirror-grant-cut, replace the missing peer before spending the balance')
    modes.add_argument('--mirror-grant-cut', action='store_true',
                       help='recover and spend partly written mirrored file grants after guest loss')
    modes.add_argument('--mixed-mirror', action='store_true',
                       help='cut a two-member ordinary Pool after file and named-volume sync')
    modes.add_argument('--ordinary-native-checkpoint', type=lambda path: Path(path).resolve(),
                       metavar='BLOCK_KO', help='hand off a checkpointed ublk volume to native block')
    p.add_argument('--expect-native-checkpoint-refusal', action='store_true',
                   help='reproduce the old module refusal instead of testing native reads')
    modes.add_argument('--ordinary-ublk-reuse', action='store_true',
                       help='churn one raw member on a standalone disk and check its cold snapshot')
    p.add_argument('--reuse-mirror', action='store_true',
                   help='run --ordinary-ublk-reuse with two direct raw members')
    p.add_argument('--reuse-mirror-cut', action='store_true',
                   help='cut after the first mirror inventory and verify acknowledged writes')
    p.add_argument('--reuse-mirror-readmission', action='store_true',
                   help='run mounted device readmission directly after a standalone mirror inventory cut')
    retry = p.add_mutually_exclusive_group()
    retry.add_argument('--raw-retirement-read-retry', action='store_true',
                       help='with --ordinary-ublk-reuse, fail one historical receipt read')
    retry.add_argument('--raw-predecessor-read-retry', action='store_true',
                       help='with --ordinary-ublk-reuse, fail the selected inventory read once')
    retry.add_argument('--raw-omission-read-retry', action='store_true',
                       help='with --ordinary-ublk-reuse, fail one exact raw omission payload read')
    modes.add_argument('--ordinary-ublk-receipt-witness', action='store_true',
                       help='test exact recovery or refusal after loss of standalone receipt selectors')
    modes.add_argument('--clean-raw-root', action='store_true',
                       help='test clean ordinary singleton flush with a damaged selected Pool root')
    modes.add_argument('--clean-mirror-receipt', action='store_true',
                       help='test a clean standalone mirror flush after one member loses a receipt selector')
    p.add_argument('--mirror-receipt-body', action='store_true',
                   help='with --clean-mirror-receipt, corrupt selected receipt bodies instead of selectors')
    p.add_argument('--mirror-root', action='store_true',
                   help='with --clean-mirror-receipt, corrupt selected Pool roots instead of selectors')
    p.add_argument('--observe-mirror-receipt-body', action='store_true',
                   help='expect the old release to acknowledge a clean flush despite receipt body loss')
    modes.add_argument('--ordinary-ublk-prefix', action='store_true',
                       help='cut named singleton ublk after its shared dependency prepare')
    modes.add_argument('--mixed-release-cursor', action='store_true',
                       help='drain a deferred volume release with FUSE and ublk held open')
    modes.add_argument('--mixed-release-reuse', action='store_true',
                       help='prove physical reuse after deferred release against a retained victim')
    modes.add_argument('--mixed-sustained', choices=('short', 'long', 'concurrent', 'concurrent-refusal', 'clean'),
                       help='churn a shared member through FUSE and ublk and cold-check both pins')
    modes.add_argument('--mixed-retire', action='store_true',
                       help='bound mounted disk slot use across repeated owner losses')
    modes.add_argument('--mixed-loss', action='store_true',
                       help='kill the FUSE Pool owner while a named ublk disk stays open')
    modes.add_argument('--mixed-loss-to-ublk', action='store_true',
                       help='recover a killed FUSE owner directly as standalone ublk in the same boot')
    modes.add_argument('--mixed-drain', choices=('active', 'exported'),
                       help='test mounted Pool labels after a failed ublk drain')
    modes.add_argument('--owner-handoff', choices=('fuse', 'ublk'),
                       help='complete old owner exit while its successor serves ordinary FUSE and ublk')
    modes.add_argument('--mixed-shutdown', action='store_true',
                       help='shut down with a busy secondary and an injected ublk final flush error')
    modes.add_argument('--clean-ublk-flush', action='store_true',
                       help='check clean Linux ublk flush failure, owner fencing and cold recovery')
    modes.add_argument('--underwidth-root-close', action='store_true',
                       help='check clean and failed joined root close on an administratively degraded mirror')
    modes.add_argument('--joined-root-close', action='store_true',
                       help='check the active block attachment after a joined root final flush fails')
    modes.add_argument('--secondary-close', action='store_true',
                       help='retain a detached secondary close error across a busy primary and export retry')
    modes.add_argument('--volume-fragment-reads', choices=('single', 'repeated'),
                       help='count exact backing payload reads of a fragmented named-volume range')
    modes.add_argument('--mixed-hold-pressure', choices=('fuse', 'ublk', 'catalog', 'property', 'destroy', 'volume-destroy', 'create', 'snapshot', 'volume', 'clone', 'resize', 'filesystem-snapshot'),
                       help='sync an already accepted write after pressure from the sibling carrier')
    modes.add_argument('--mixed-resize-pressure', action='store_true',
                       help='verify low-space shrink refuses without writing and reopens exact')
    modes.add_argument('--mixed-pressure', action='store_true',
                       help='verify the synced FUSE and named ublk prefix through low-space refusal and clean reopen')
    modes.add_argument('--mixed-export', action='store_true',
                       help='test export with FUSE and a delegated block disk still open')
    modes.add_argument('--volume-snapshot-scrub', action='store_true',
                       help='scrub a retained volume before and after damaging its old-only payload')
    modes.add_argument('--volume-scrub', action='store_true',
                       help='scrub a live and retained volume, with isolated damage in each')
    modes.add_argument('--volume-scrub-mirror', action='store_true',
                       help='scrub a live and retained volume after damage to one copy')
    modes.add_argument('--import-pid-reuse', choices=('fuse', 'ublk'),
                       help='recover a real local Pool owner after Linux reuses its PID')
    modes.add_argument('--ordinary-ublk-queue-loss',
                       choices=('check', 'baseline', 'stop-baseline', 'stop-check'),
                       help='test a fatal mounted data-queue poll with the original named ublk descriptor open')
    modes.add_argument('--ordinary-ublk-startup', choices=('recover', 'blocked', 'cross-name', 'released-record', 'released-record-blocked', 'host-refused', 'queue-refused', 'queue-open-refused', 'allocation-refused', 'no-safe-stop'),
                       help='check standalone ublk startup admission and interrupted publication')
    modes.add_argument('--ordinary-ublk-siblings', choices=('recover', 'close-error', 'space', 'group-cut', 'group-mirror-cut', 'admin-close', 'dsync') + MIRROR_CEILING_MODES,
                       help='check standalone sibling recovery, close error, sparse write admission, grouped FLUSH cut, admin custody at close, or synchronous writes')
    modes.add_argument('--ordinary-ublk-status', choices=('busy', 'blocked'),
                       help='check live status during a held standalone member sync')
    modes.add_argument('--ordinary-ublk-map', action='store_true',
                       help='cut a named volume grown across a radix boundary, then shrink and restore')
    modes.add_argument('--ordinary-ublk-fence', action='store_true',
                       help='test named ublk I/O after a sibling publication requires a fresh owner')
    modes.add_argument('--ordinary-fuse', action='store_true',
                   help='run the named Pool receipt interruption instead of explicit-member takeover')
    modes.add_argument('--ordinary-receipt-damage', action='store_true',
                       help='compare damaged selecting receipts before and after FUSE acknowledgement')
    modes.add_argument('--ordinary-fuse-choice-loss', action='store_true',
                       help='erase receipt choices before and after ordinary FUSE acknowledgement')
    modes.add_argument('--ordinary-fuse-mixed-io', action='store_true',
                       help='cut after synced mixed buffered, direct, and mapped file edits')
    modes.add_argument('--ordinary-fuse-snapshots', action='store_true',
                       help='cut after eight acknowledged mounted snapshots, then delete one and reopen')
    modes.add_argument('--ordinary-fuse-pressure', type=int, choices=(64, 96),
                       help='exercise clean refusal, export and cold reopen on 64 MiB plus the selected member size')
    modes.add_argument('--ordinary-first-publication', action='store_true',
                       help='cut the first writable Pool mount before a catalog is selected')
    p.add_argument('--raw-receipt-final-witness', action='store_true',
                   help='erase the first receipt copy during the final selecting sync')
    p.add_argument('--raw-span-final-witness', action='store_true',
                   help='erase the first span copy during the final selecting sync')
    p.add_argument('--raw-receipt-cold-repair', action='store_true',
                   help='with --ordinary-ublk-fence, lose the original receipt selector during repair')
    p.add_argument('--raw-span-cold-repair', action='store_true',
                   help='with --ordinary-ublk-fence, test a disappearing recovery witness')
    p.add_argument('--raw-span-mate-fence', choices=('serial-seal', 'inventory'),
                   help='erase the untouched live predecessor before the first span selector write')
    p.add_argument('--raw-inventory-fence', action='store_true',
                   help='with --ordinary-ublk-fence, inject a raw inventory selection error instead')
    p.add_argument('--raw-inventory-metadata-fence', choices=('descriptor', 'inventory', 'receipt-body'),
                   help='damage selected predecessor metadata before successor staging')
    p.add_argument('--raw-inventory-receipt-fence', action='store_true',
                   help='with --raw-inventory-fence, replace one canonical receipt selector instead')
    p.add_argument('--standalone-export', choices=('busy', 'retired', 'retired-short', 'retired-rollback-sync'),
                   help='also check standalone export refusal or recovery after a label-write failure')
    p.add_argument('--mixed-receipt', choices=('prepare', 'select'),
                   help='cut before any selector or after the first selector becomes durable')
    p.add_argument('--mixed-receipt-witness', action='store_true',
                   help='erase both synced selection copies on the mounted ublk member before cold recovery')
    p.add_argument('--require-mirror-batch', action='store_true',
                   help='require both canonical pairs to be appended in one write each and synced before selection')
    p.add_argument('--mirror-prepare-workers', type=int, choices=(0, 1),
                   help='with --require-mirror-batch, check the inline path (0) or the separate ublk prepare worker (1)')
    p.add_argument('--standalone-target-probe', action='store_true',
                   help='refuse a missing standalone volume before repairing an interrupted Pool decision')
    erasure = p.add_mutually_exclusive_group()
    erasure.add_argument('--mixed-erasure', action='store_const', const='2+1',
                         help='use a three-member 2+1 stripe in the mixed-carrier test')
    erasure.add_argument('--mixed-erasure-3plus1', dest='mixed_erasure', action='store_const', const='3+1',
                         help='use a four-member 3+1 stripe in the mixed-carrier test')
    opts = p.parse_args()
    if opts.mirror_receipt_body and not opts.clean_mirror_receipt:
        p.error('--mirror-receipt-body requires --clean-mirror-receipt')
    if opts.mirror_root and (not opts.clean_mirror_receipt or opts.mirror_receipt_body):
        p.error('--mirror-root requires --clean-mirror-receipt without --mirror-receipt-body')
    if opts.observe_mirror_receipt_body and not (opts.mirror_receipt_body or opts.mirror_root):
        p.error('--observe-mirror-receipt-body requires --mirror-receipt-body or --mirror-root')
    if opts.expect_native_checkpoint_refusal and not opts.ordinary_native_checkpoint:
        p.error('--expect-native-checkpoint-refusal requires --ordinary-native-checkpoint')
    if opts.mixed_release_mirror and not (opts.mixed_release_cursor or opts.mixed_release_reuse):
        p.error('--mixed-release-mirror requires --mixed-release-cursor or --mixed-release-reuse')
    if opts.mixed_release_mirror_cut and (not opts.mixed_release_mirror or not opts.mixed_release_cursor or
            opts.mixed_release_scrub or opts.mixed_release_oversized):
        p.error('--mixed-release-mirror-cut requires a plain mirror release cursor')
    if opts.mixed_release_oversized and not opts.mixed_release_cursor:
        p.error('--mixed-release-oversized requires --mixed-release-cursor')
    if opts.mixed_release_seal_cut and (not opts.mixed_release_oversized or opts.mixed_release_mirror):
        p.error('--mixed-release-seal-cut requires --mixed-release-cursor --mixed-release-oversized without a mirror')
    if opts.mixed_release_scrub and (not opts.mixed_release_cursor or opts.mixed_release_oversized):
        p.error('--mixed-release-scrub requires --mixed-release-cursor without --mixed-release-oversized')
    if opts.mixed_release_inventory_cut and not opts.mixed_release_reuse:
        p.error('--mixed-release-inventory-cut requires --mixed-release-reuse')
    if opts.mixed_sustained_mirror and not opts.mixed_sustained:
        p.error('--mixed-sustained-mirror requires --mixed-sustained')
    concurrent = ('concurrent', 'concurrent-refusal')
    if opts.mixed_sustained_mirror_64m and (not opts.mixed_sustained_mirror or opts.mixed_sustained not in concurrent):
        p.error('--mixed-sustained-mirror-64m requires a concurrent mixed sustained mirror')
    if opts.mixed_sustained == 'concurrent-refusal' and not opts.mixed_sustained_mirror_64m:
        p.error('--mixed-sustained concurrent-refusal requires --mixed-sustained-mirror-64m')
    if opts.mixed_sustained in ('concurrent', 'clean') and not opts.mixed_sustained_mirror:
        p.error(f'--mixed-sustained {opts.mixed_sustained} requires --mixed-sustained-mirror')
    if opts.mixed_sustained_survivor and (opts.mixed_sustained != 'concurrent'
            or not opts.mixed_sustained_mirror_64m or opts.mixed_sustained_inventory_cut):
        p.error('--mixed-sustained-survivor requires --mixed-sustained concurrent --mixed-sustained-mirror-64m without an inventory cut')
    if opts.mixed_sustained_reclaim_page_cut:
        if (opts.mixed_sustained != 'concurrent' or not opts.mixed_sustained_mirror
                or not opts.mixed_sustained_mirror_64m):
            p.error('--mixed-sustained-reclaim-page-cut requires concurrent 64 MiB mirror sustained mode')
        if opts.mixed_sustained_inventory_cut or opts.mixed_sustained_pinned or opts.mixed_sustained_survivor:
            p.error('--mixed-sustained-reclaim-page-cut must run without other sustained matrix arms')
    if opts.mixed_sustained_inventory_cut and (opts.mixed_sustained != 'concurrent' or not opts.mixed_sustained_mirror_64m):
        p.error('--mixed-sustained-inventory-cut requires --mixed-sustained concurrent --mixed-sustained-mirror-64m')
    if opts.mixed_sustained_pinned:
        if opts.mixed_sustained_mirror:
            if (not opts.mixed_sustained_mirror_64m or opts.mixed_sustained_inventory_cut
                    or opts.mixed_sustained_survivor):
                p.error('a held mirror scrub requires the 64 MiB churn fixture without another matrix arm')
        elif opts.mixed_sustained != 'short':
            p.error('a held singleton scrub requires --mixed-sustained short')
    # Both modes share the same guest and snapshot corruption regression.
    opts.volume_scrub |= opts.volume_scrub_mirror
    opts.volume_snapshot_scrub |= opts.volume_scrub
    if (opts.raw_retirement_read_retry or opts.raw_predecessor_read_retry or
            opts.raw_omission_read_retry) and not opts.ordinary_ublk_reuse:
        p.error('raw read retry requires --ordinary-ublk-reuse')
    opts.reuse_mirror_cut |= opts.reuse_mirror_readmission
    opts.reuse_mirror |= opts.reuse_mirror_cut
    if opts.reuse_mirror and (not opts.ordinary_ublk_reuse or opts.raw_retirement_read_retry
                              or opts.raw_predecessor_read_retry):
        p.error('--reuse-mirror requires --ordinary-ublk-reuse without raw read faults')
    if opts.require_mirror_batch and not (opts.mixed_mirror and opts.mixed_receipt and not opts.mixed_erasure):
        p.error('--require-mirror-batch requires a replicated --mixed-mirror with --mixed-receipt')
    if opts.mixed_receipt_witness and not (opts.require_mirror_batch and opts.mixed_receipt == 'select'):
        p.error('--mixed-receipt-witness requires --mixed-mirror --mixed-receipt select --require-mirror-batch')
    if opts.mirror_prepare_workers is not None and not opts.require_mirror_batch:
        p.error('--mirror-prepare-workers requires --require-mirror-batch')
    if opts.raw_receipt_cold_repair and (not opts.ordinary_ublk_fence or opts.raw_receipt_final_witness
                                         or opts.raw_span_final_witness or opts.raw_span_cold_repair
                                         or opts.raw_span_mate_fence or opts.raw_inventory_fence
                                         or opts.standalone_export):
        p.error('--raw-receipt-cold-repair requires --ordinary-ublk-fence without another fence arm')
    if opts.raw_receipt_final_witness and (not opts.ordinary_ublk_fence or opts.raw_span_cold_repair
                                           or opts.raw_span_mate_fence or opts.raw_inventory_fence
                                           or opts.standalone_export):
        p.error('--raw-receipt-final-witness requires --ordinary-ublk-fence without another fence arm')
    if opts.raw_span_final_witness and (not opts.ordinary_ublk_fence or opts.raw_receipt_final_witness
                                       or opts.raw_span_cold_repair or opts.raw_span_mate_fence
                                       or opts.raw_inventory_fence or opts.standalone_export):
        p.error('--raw-span-final-witness requires --ordinary-ublk-fence without another fence arm')
    if opts.raw_span_cold_repair and (not opts.ordinary_ublk_fence or opts.raw_span_mate_fence
                                      or opts.raw_inventory_fence or opts.standalone_export):
        p.error('--raw-span-cold-repair requires --ordinary-ublk-fence without another fence arm')
    if opts.raw_span_mate_fence and (not opts.ordinary_ublk_fence or opts.raw_inventory_fence or opts.standalone_export):
        p.error('--raw-span-mate-fence requires --ordinary-ublk-fence without another fence arm')
    if opts.raw_inventory_metadata_fence and (not opts.raw_inventory_fence or opts.raw_inventory_receipt_fence):
        p.error('--raw-inventory-metadata-fence requires --raw-inventory-fence without receipt damage')
    if opts.raw_inventory_receipt_fence and not opts.raw_inventory_fence:
        p.error('--raw-inventory-receipt-fence requires --raw-inventory-fence')
    if opts.raw_inventory_fence and (not opts.ordinary_ublk_fence or opts.standalone_export):
        p.error('--raw-inventory-fence requires --ordinary-ublk-fence without --standalone-export')
    if opts.standalone_target_probe and not (
            opts.mixed_mirror and opts.mixed_receipt == 'select' and not opts.mixed_erasure):
        p.error('--standalone-target-probe requires replicated --mixed-mirror --mixed-receipt select')
    if opts.standalone_export and not opts.ordinary_ublk_fence:
        p.error('--standalone-export requires --ordinary-ublk-fence')
    if not opts.mixed_mirror and (opts.mixed_receipt or opts.mixed_erasure):
        p.error('mixed receipt and erasure options require --mixed-mirror')
    # The raw mirror can store the prepare in a different batch from the
    # root payload. Stop at the selector boundary in both carrier orders.
    if opts.mixed_mirror and not opts.mixed_erasure and opts.mixed_receipt is None:
        opts.mixed_receipt = 'prepare'
    if opts.mixed_rename_sync_first and opts.mixed_hold_pressure != 'catalog':
        p.error('--mixed-rename-sync-first requires --mixed-hold-pressure catalog')
    if opts.mixed_pressure_mirror and opts.mixed_hold_pressure not in ('catalog', 'property', 'destroy', 'volume-destroy', 'create', 'filesystem-snapshot', 'snapshot', 'volume', 'clone', 'resize'):
        p.error('--mixed-pressure-mirror requires --mixed-hold-pressure catalog, property, destroy, volume-destroy, create, filesystem-snapshot, snapshot, volume, clone, or resize')
    if opts.mixed_hold_pressure == 'resize' and not opts.mixed_pressure_mirror:
        p.error('--mixed-hold-pressure resize requires --mixed-pressure-mirror')
    opts.mixed_loss |= opts.mixed_retire
    receipt_damage = opts.ordinary_receipt_damage
    opts.ordinary_fuse |= (receipt_damage or opts.ordinary_fuse_choice_loss or opts.ordinary_first_publication or
                           opts.ordinary_fuse_snapshots or opts.ordinary_fuse_mixed_io or
                           bool(opts.ordinary_fuse_pressure))
    if opts.mirror_grant_rebuild and not opts.mirror_grant_cut:
        p.error('--mirror-grant-rebuild requires --mirror-grant-cut')
    if (opts.mirror_rebuild or opts.mirror_grant_rebuild or opts.mixed_sustained_survivor) and opts.jq is None:
        p.error('supply --jq for mirror rebuild')
    if not opts.ordinary_fuse and not opts.mirror_rebuild and opts.ublk is None:
        p.error("supply a matching ublk module or 'builtin' for block tests")
    dst = opts.artifacts
    if ',' in str(dst):
        p.error('QEMU disk path cannot contain a comma')
    os.umask(0o077)
    dst.mkdir(mode=0o700)
    stage(opts, dst)
    if opts.external_boot:
        shutil.copyfile(opts.kernel, dst / 'bzImage')
        with (dst / 'boot.sha256').open('x') as manifest:
            for name in ('bzImage', 'boot.cpio.gz'):
                with (dst / name).open('rb') as f:
                    print(f'{hashlib.file_digest(f, "sha256").hexdigest()}  {name}', file=manifest)
        if opts.external_boot == 'stage':
            return
    if opts.mirror_grant_cut:
        a, b = (dst / name for name in ('mirror-a.raw', 'mirror-b.raw'))
        for disk in (a, b):
            with disk.open('xb') as image:
                image.truncate(96 << 20)
        seen = boot(opts, 'mixed-grant-seed:file-first', a, members=(b,),
                    cut_when=('M2:grant-files-synced 4194304',), expect=('M2:grant-volume-synced ',))
        blocks = int(next(line.split()[-1] for line in seen if line.startswith('M2:grant-volume-synced ')))
        if not 0 < blocks < 112:
            raise RuntimeError(f'invalid acknowledged volume prefix: {blocks}')
        if opts.mirror_grant_rebuild:
            # Never present the original peer again, including on the final boot.
            b = dst / 'replacement.raw'
            with b.open('xb') as image:
                image.truncate(a.stat().st_size)
            boot(opts, 'rebuild-grants', a, members=(b,),
                 expect=('M2:grant-rebuild-survivor-readonly', 'M2:grant-rebuilt-pair'))
        for mode, spent in [('resume', 4194304), ('final', 8388608)]:
            boot(opts, f'mixed-grant-{mode}:file-first', a, members=(b,),
                 extra_cmdline=f'tidefs_grant_blocks={blocks}',
                 expect=(f'M2:grant-balance {8388608 - spent}', f'M2:grant-recovered {spent} {blocks}'),
                 cut_when=('M2:grant-files-synced 8388608',) if mode == 'resume' else ())
        return
    if opts.mixed_release_reuse:
        mixed_release_reuse(opts)
        return
    if opts.mixed_release_cursor:
        disk = dst / 'release-a.raw'
        peers = (dst / 'release-b.raw',) if opts.mixed_release_mirror else ()
        for member in (disk, *peers):
            with member.open('xb') as image:
                image.truncate(128 << 20)
        cmdline = 'tidefs_release_oversized=1' if opts.mixed_release_oversized else ''
        extra = ('M2:volume-reclaim-debt-drained',)
        if opts.mixed_release_oversized:
            extra += ('M2:mixed-release-oversized ',)
        if opts.mixed_release_scrub:
            cmdline = 'tidefs_release_scrub=1'
            extra = ('M2:mixed-release-scrub-paused ', 'M2:mixed-release-scrub-exact')
        if opts.mixed_release_mirror_cut:
            boot(opts, 'mixed-release-live:volume-first', disk, members=peers,
                 extra_cmdline='tidefs_release_cut=mirror',
                 cut_when=('M2:mirror-release-left-retirement-synced ', 'M2:mixed-release-synced'),
                 expect=('M2:mixed-release-held', 'M2:volume-reclaim-debt-held '),
                 forbid=('M2:mixed-release-drained ', 'M2:volume-reclaim-debt-drained'))
            boot(opts, 'mixed-release-cold:volume-first', disk, members=peers,
                 extra_cmdline='tidefs_release_recovery=1',
                 expect=('M2:mixed-release-cold-exact', 'M2:mixed-clean-export'))
            return
        if opts.mixed_release_seal_cut:
            phase = opts.mixed_release_seal_cut
            marker = 'M2:release-before-seal ' if phase == 'before' else 'M2:release-first-seal-synced '
            boot(opts, 'mixed-release-live:volume-first', disk, extra_cmdline=f'{cmdline} tidefs_release_cut={phase}-seal',
                 cut_when=(marker,), expect=('M2:mixed-release-held', 'M2:mixed-release-synced',
                     'M2:mixed-release-oversized ', 'M2:volume-reclaim-debt-held '),
                 forbid=('M2:volume-reclaim-debt-drained', 'M2:mixed-release-live-exact'))
            with disk.open('rb') as member:
                seats = []
                for offset in (274432, 278528):
                    member.seek(offset)
                    magic, generation = struct.unpack('<8sQ', member.read(16))
                    if magic != b'TFRAWSEL':
                        raise RuntimeError(f'{phase}: missing serial selector')
                    seats.append(generation)
            if seats != ([2, 2] if phase == 'before' else [2, 3]):
                raise RuntimeError(f'{phase}: unexpected serial selector pair {seats}')
            boot(opts, 'mixed-release-cold:volume-first', disk,
                 extra_cmdline=f'{cmdline} tidefs_release_recovery=1',
                 expect=('M2:mixed-release-cold-exact', 'M2:mixed-clean-export'))
            return
        boot(opts, 'mixed-release-live:volume-first', disk, members=peers, extra_cmdline=cmdline,
             cut_when=('M2:mixed-release-live-exact',),
             expect=('M2:mixed-release-held', 'M2:mixed-release-synced',
                     'M2:mixed-release-drained ', 'M2:volume-reclaim-debt-held ') + extra)
        boot(opts, 'mixed-release-cold:volume-first', disk, members=peers, extra_cmdline=cmdline,
             expect=('M2:mixed-release-cold-exact', 'M2:mixed-clean-export'))
        return
    if opts.mixed_sustained:
        mixed_sustained(opts)
        return
    if opts.ordinary_ublk_receipt_witness:
        ordinary_ublk_receipt_witness(opts)
        return
    if opts.clean_raw_root:
        clean_raw_root(opts)
        return
    if opts.clean_mirror_receipt:
        clean_mirror_receipt(opts)
        return
    if opts.reuse_mirror:
        disks = [dst / f'mirror-{name}.raw' for name in ('a', 'b')]
        for disk in disks:
            with disk.open('xb') as image:
                image.truncate(16 << 20)
        if opts.reuse_mirror_cut:
            marker = 'M2:mirror-inventory-cut '
            seen = boot(opts, 'volume-fence-reuse-mirror-cut', disks[0], members=disks[1:],
                        cut_when=(marker,), forbid=('M2:mirror-reuse-result ',))
            fields = dict(field.split('=') for field in next(s for s in seen if s.startswith(marker)).split()[1:])
            epochs = []
            for disk in disks:
                epoch, _, size = selected_span(disk)
                epochs.append((epoch, size))
            chosen, old = sorted(epochs, reverse=True)
            if chosen[0] != int(fields['generation']) or chosen[1] == 0 or chosen[0] <= old[0] or old[1] != 0:
                raise RuntimeError(f'not a mixed inventory cut: {epochs}')
            print(f'M2-host: independent inventory epochs at cut {epochs}', flush=True)
            completed = int(fields['offset'])
            if opts.reuse_mirror_readmission:
                boot(opts, 'volume-fence-reuse-mirror-readmission', disks[0], members=disks[1:],
                     expect=('M2:mirror-readmission-complete', 'M2:mirror-readmission-exported'))
                boot(opts, 'volume-fence-reuse-mirror-close', disks[0], members=disks[1:],
                     extra_cmdline=f'tidefs_reuse_count={completed}',
                     expect=('M2:standalone-reuse-live-cold-exact', 'M2:mirror-reuse-clean-close'))
            seen = boot(opts, 'volume-fence-reuse-mirror-resume', disks[0], members=disks[1:],
                        extra_cmdline=f'tidefs_reuse_count={completed}',
                        cut_when=('M2:mirror-reuse-result ',),
                        expect=('M2:standalone-reuse-live-cold-exact',))
            result = next(s for s in seen if s.startswith('M2:mirror-reuse-result '))
            if result != 'M2:mirror-reuse-result 4096 exact' or 'M2:standalone-reuse-new-block' not in seen:
                raise RuntimeError(f'mirror did not resume through 4096 acknowledged writes: {result}')
            for disk in disks:
                print(f'{disk.name}: inventory {verify_inventory_selectors(disk)}')
            boot(opts, 'volume-fence-reuse-mirror-cold', disks[0], members=disks[1:],
                 extra_cmdline='tidefs_reuse_count=4096',
                 expect=('M2:standalone-reuse-live-cold-exact',
                         'M2:standalone-reuse-snapshot-cold-exact'))
            return
        seen = boot(opts, 'volume-fence-reuse-mirror-churn', disks[0], members=disks[1:],
                    cut_when=('M2:mirror-reuse-result ',))
        completed, outcome = next(s for s in seen if s.startswith('M2:mirror-reuse-result ')).split()[1:]
        if outcome != 'enospc' and (outcome != 'exact' or completed != '4096' or
                'M2:standalone-reuse-new-block' not in seen):
            raise RuntimeError(f'unexpected live result: {completed} {outcome}')
        if outcome == 'exact':
            for disk in disks:
                print(f'{disk.name}: inventory {verify_inventory_selectors(disk)}')
        boot(opts, 'volume-fence-reuse-mirror-cold', disks[0], members=disks[1:],
             extra_cmdline=f'tidefs_reuse_count={int(completed)}',
             expect=('M2:standalone-reuse-live-cold-exact',
                     'M2:standalone-reuse-snapshot-cold-exact'))
        if outcome == 'enospc':
            raise RuntimeError(f'unchanged working set exhausted a mirror after {completed} durable overwrites')
        return
    if opts.ordinary_native_checkpoint:
        ordinary_native_checkpoint(opts)
        return
    if opts.ordinary_ublk_reuse:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(16 << 20)
        phase = 'reuse-churn'
        retried = ()
        if opts.raw_retirement_read_retry:
            phase = 'reuse-retry'
            retried = ('M2:ublk-idle-retirement-read-failed ', 'M2:ublk-idle-retirement-retried ')
        elif opts.raw_predecessor_read_retry:
            phase = 'reuse-retry-predecessor'
            retried = ('M2:ublk-idle-checkpoint-predecessor-read-failed ',
                       'M2:ublk-idle-retirement-retried ', 'M2:ublk-idle-checkpoint-unchanged-receipt ')
        elif opts.raw_omission_read_retry:
            phase = 'reuse-retry-omission'
            retried = ('M2:ublk-idle-checkpoint-omission-read-failed ',
                       'M2:ublk-idle-retirement-retried ', 'M2:ublk-idle-checkpoint-unchanged-receipt ',
                       'M2:ublk-idle-checkpoint-omission-retired ')
        boot(opts, f'volume-fence-{phase}', disk,
             cut_when=(*retried, 'M2:standalone-reuse-new-block', 'M2:standalone-reuse-4096-exact'),
             forbid=('M2:ublk-idle-retirement-no-retry',))
        verify_inventory_selectors(disk)
        boot(opts, 'volume-fence-reuse-cold', disk,
             expect=('M2:standalone-reuse-live-cold-exact',
                     'M2:standalone-reuse-snapshot-cold-exact'))
        return
    if opts.mirror_rebuild:
        mirror_rebuild(opts)
        return
    if opts.ordinary_fuse_mixed_io:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'fuse-mixed-io-seed', disk,
             cut_when=('M2:fuse-mixed-io-acked-with-mapping-held',))
        boot(opts, 'fuse-mixed-io-cold', disk, expect=('M2:fuse-mixed-io-cold-exact',))
        return
    if opts.ordinary_fuse_snapshots:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'fuse-snapshot-seed', disk, cut_when=('M2:fuse-snapshot-eight-acked',))
        boot(opts, 'fuse-snapshot-delete', disk, expect=('M2:fuse-snapshot-deleted-and-exported',))
        boot(opts, 'fuse-snapshot-reopen', disk, expect=('M2:fuse-snapshot-seven-exact',))
        return
    if opts.ordinary_fuse_pressure:
        disks = [dst / f'member-{n}.raw' for n in range(2)]
        for disk, size in zip(disks, (64, opts.ordinary_fuse_pressure)):
            with disk.open('xb') as image:
                image.truncate(size << 20)
        fill = boot(opts, 'fuse-pressure-fill', disks[0], members=disks[1:],
                    expect=('M2:fuse-pressure-refused ', 'M2:fuse-pressure-exact ',
                            'M2:fuse-pressure-exported'))
        reopen = boot(opts, 'fuse-pressure-reopen', disks[0], members=disks[1:],
                      expect=('M2:fuse-pressure-exact ', 'M2:fuse-pressure-reopened'))
        def count(lines, prefix):
            return int(next(line for line in lines if line.startswith(prefix)).split()[-2])

        admitted = count(fill, 'M2:fuse-pressure-refused ')
        floor = 100 if opts.ordinary_fuse_pressure == 64 else 120
        if admitted < floor:
            raise RuntimeError(f'member pair stranded space: accepted only {admitted} MiB')
        if admitted != count(fill, 'M2:fuse-pressure-exact ') or admitted != count(reopen, 'M2:fuse-pressure-exact '):
            raise RuntimeError('the acknowledged prefix changed on reopen')
        return
    if opts.import_pid_reuse:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        arm = opts.import_pid_reuse
        boot(opts, f'volume-fence-pid-reuse-{arm}', disk,
             expect=(f'M2:import-pid-reused {arm} ', f'M2:import-pid-reopened {arm}'))
        return
    if opts.ordinary_ublk_prefix:
        ordinary_ublk_prefix(opts)
        return
    if opts.mixed_loss_to_ublk:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'mixed-owner-loss-to-ublk:volume-first', disk,
             expect=('M2:mixed-old-disk-rejects-io', 'M2:standalone-seed-exact',
                     'M2:standalone-fuse-loss-exported'))
        boot(opts, 'mixed-owner-loss-cold:volume-first', disk,
             expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.mixed_loss:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        mode = 'owner-retire' if opts.mixed_retire else 'owner-loss'
        first = ('M2:mixed-slots-bounded', 'M2:mixed-live-sibling-preserved') if opts.mixed_retire else (
            'M2:mixed-old-disk-rejects-io',)
        boot(opts, f'mixed-{mode}:volume-first', disk,
             expect=(*first, 'M2:mixed-recovered-and-advanced', 'M2:mixed-clean-export'))
        boot(opts, 'mixed-final:volume-first', disk,
             expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.mixed_drain:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'mixed-drain-fail:volume-first', disk,
             expect=('M2:mixed-drain-member-sync-injected ', f'M2:mixed-drain-label {opts.mixed_drain.upper()}'))
        boot(opts, 'mixed-drain-recover:volume-first', disk,
             expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.owner_handoff:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, f'mixed-handoff-{opts.owner_handoff}:volume-first', disk,
             expect=('M2:owner-handoff-successor-serving', 'M2:owner-handoff-successor-exported'))
        boot(opts, 'mixed-final:volume-first', disk,
             expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.mixed_shutdown:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'mixed-shutdown-fail:volume-first', disk,
             expect=('M2:mixed-owner-held-descriptor-synced', 'M2:mixed-drain-member-sync-injected ',
                     'M2:mixed-shutdown-both-errors',
                     'M2:mixed-drain-label ACTIVE'))
        boot(opts, 'mixed-shutdown-recover:volume-first', disk,
             expect=('M2:mixed-secondary-exact', 'M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.clean_ublk_flush:
        for fault in (False, True):
            mode = 'fault' if fault else 'clean'
            disk = dst / f'{mode}.raw'
            with disk.open('xb') as image:
                image.truncate(128 << 20)
            observed = ('M2:clean-ublk-member-sync-injected ', 'M2:clean-ublk-original-eio',
                        'M2:clean-ublk-followup-refused', 'M2:clean-ublk-owner-fenced') if fault else (
                            'M2:clean-ublk-first-acked', 'M2:clean-ublk-followup-acked')
            boot(opts, f'mixed-clean-ublk-{mode}:volume-first', disk, expect=observed,
                 cut_when=('M2:clean-ublk-ready-for-cut',),
                 forbid=('M2:clean-ublk-followup-acked',) if fault else ('M2:clean-ublk-member-sync-injected ',))
            recovered = 'drain-recover' if fault else 'root-close-recover'
            boot(opts, f'mixed-{recovered}:volume-first', disk,
                 expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.underwidth_root_close:
        for fault in (False, True):
            mode = 'fault' if fault else 'clean'
            disks = [dst / f'{mode}-{name}.raw' for name in ('a', 'b')]
            for disk in disks:
                with disk.open('xb') as image:
                    image.truncate(128 << 20)
            observed = ('M2:root-close-member-sync-injected ', 'M2:root-close-original-error',
                        'M2:underwidth-readmission-refused', 'M2:root-close-sibling-refused') if fault else (
                            'M2:underwidth-readmission-live',)
            boot(opts, f'mixed-underwidth-{mode}:volume-first', disks[0], members=disks[1:],
                 expect=('M2:underwidth-reads-exact', *observed),
                 cut_when=('M2:underwidth-ready-for-cut',),
                 forbid=('M2:underwidth-readmission-live',) if fault else ('M2:root-close-member-sync-injected ',))
            recovered = 'underwidth-recover' if fault else 'root-close-recover'
            recovery = ('M2:mixed-successor-exact', 'M2:mixed-clean-export')
            if fault:
                recovery += ('M2:underwidth-readmission-cold',)
            boot(opts, f'mixed-{recovered}:volume-first', disks[0], members=disks[1:], expect=recovery)
        return
    if opts.joined_root_close:
        for fault in (False, True):
            mode = 'failed' if fault else 'clean'
            disk = dst / f'{mode}.raw'
            with disk.open('xb') as image:
                image.truncate(128 << 20)
            if fault:
                boot(opts, 'mixed-root-close-fail:volume-first', disk,
                     expect=('M2:root-close-member-sync-injected ', 'M2:root-close-original-error',
                             'M2:root-close-sibling-refused'),
                     cut_when=('M2:root-close-ready-for-cut',),
                     forbid=('M2:root-close-sibling-acked',))
                boot(opts, 'mixed-drain-recover:volume-first', disk,
                     expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))
            else:
                boot(opts, 'mixed-root-close-clean:volume-first', disk,
                     expect=('M2:root-close-sibling-acked',), cut_when=('M2:root-close-ready-for-cut',))
                boot(opts, 'mixed-root-close-recover:volume-first', disk,
                     expect=('M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.secondary_close:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'mixed-secondary-close-fail:volume-first', disk,
             expect=('M2:secondary-close-member-sync-injected ', 'M2:secondary-close-first-error',
                     'M2:secondary-close-retry-failed', 'M2:mixed-drain-label ACTIVE'))
        boot(opts, 'mixed-secondary-close-recover:volume-first', disk,
             expect=('M2:mixed-secondary-exact', 'M2:mixed-successor-exact', 'M2:mixed-clean-export'))
        return
    if opts.volume_fragment_reads:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'mixed-span-seed:volume-first', disk, expect=('M2:mixed-clean-export',))
        loads = 1 if opts.volume_fragment_reads == 'single' else 8
        boot(opts, 'mixed-span-verify:volume-first', disk,
             expect=('M2:volume-fragment-spans-exact', 'M2:volume-fragment-read-ops-per-sec ',
                     f'M2:volume-fragment-base-fetches {loads} matched', 'M2:mixed-clean-export'))
        return
    if opts.mixed_pressure or opts.mixed_resize_pressure or opts.mixed_hold_pressure:
        disk = dst / ('mirror-a.raw' if opts.mixed_pressure_mirror else 'singleton.raw')
        members = (dst / 'mirror-b.raw',) if opts.mixed_pressure_mirror else ()
        roster = 'M2:mixed-layout replicated=2 2' if members else 'M2:mixed-layout single 1'
        resize, held = opts.mixed_resize_pressure, opts.mixed_hold_pressure
        first = opts.mixed_rename_sync_first
        provision = 'M2:mixed-provision-refused-without-writes volume '
        markers = ('M2:mixed-resize-detach-acked', provision,
                   'M2:mixed-resize-refused-without-writes') if resize else ()
        if held:
            carrier = 'ublk' if held in ('ublk', 'filesystem-snapshot') else 'fuse'
            markers = ('M2:mixed-held-write-accepted', f'M2:mixed-held-write-synced {carrier} ')
            if held == 'catalog':
                if first:
                    markers = ('M2:mixed-both-writes-accepted', f'M2:mixed-both-synced {first} ',
                               f'M2:mixed-first-synced {first}', f'M2:mixed-both-exact {first}',
                               'M2:mixed-create-refused-without-writes ')
                markers += ('M2:mixed-catalog-refused-without-writes ',)
            elif held == 'property':
                markers += ('M2:mixed-property-refused-without-writes ',)
            elif held in ('create', 'destroy', 'volume-destroy'):
                markers += (f'M2:mixed-{held}-refused-without-writes ',)
                if held == 'volume-destroy':
                    markers += ('M2:mixed-volume-destroy-handoff-deferred',)
            elif held in ('snapshot', 'filesystem-snapshot'):
                markers += (f'M2:mixed-{held}-refused-without-writes ',)
            elif held in ('volume', 'clone'):
                markers += (f'M2:mixed-provision-refused-without-writes {held} ',)
            elif held == 'resize':
                markers += ('M2:mixed-resize-refused-without-writes', 'M2:mixed-resize-geometry-and-tail-exact')
        member_mib = (12 if held == 'filesystem-snapshot' else 10) if members else 16
        if resize:
            member_mib = 10
        for member in (disk, *members):
            with member.open('xb') as image:
                image.truncate(member_mib << 20)
        mode = f'pressure-hold-{held}' if held else 'pressure-resize' if resize else 'pressure-fill'
        seen = boot(opts, f'mixed-{mode}:volume-first', disk,
                    members=members,
                    expect=(roster, 'M2:mixed-pressure-exact ', 'M2:mixed-clean-export',
                            'M2:mixed-pressure-exported-label', *markers))
        exact = next(line for line in seen if line.startswith('M2:mixed-pressure-exact '))
        _, volumes, files = exact.split()
        v, f = int(volumes), int(files)
        if first:
            boundary = next(line.split() for line in seen if line.startswith(markers[1]))
            enough = (boundary[2:] == [volumes, files]
                      and (v, f) == ((480, 16) if members else (1648, 68)))
        elif held:
            synced = next(line.split() for line in seen if line.startswith(markers[1]))
            sibling, warm, limit = (f, 68, 512) if held == 'ublk' else (v, 544, 4096)
            enough = (synced[2:4] == [volumes, files]
                      and (v == 544 if held == 'ublk' else f == 68)
                      and ((warm < sibling < limit and synced[4:] == ['write-refused'])
                           or (sibling == limit and synced[4:] == ['limit'])))
            if held == 'filesystem-snapshot':
                enough = (synced[2:4] == [volumes, files]
                          and (v, f) == ((128, 16) if members else (1648, 68))
                          and synced[4:] == ['snapshot-refused'])
            if members and held in ('catalog', 'property', 'destroy', 'volume-destroy'):
                enough = (synced[2:4] == [volumes, files] and int(files) == 16
                          and 128 < int(volumes) < 4096 and synced[4:] == ['write-refused'])
            if members and held in ('create', 'snapshot', 'volume', 'clone', 'resize'):
                enough = (synced[2:4] == [volumes, files]
                          and (v, f) == (128, 16) and synced[4:] == ['catalog-refused'])
            boundary = synced
        else:
            boundary = [line.split()[1:] for line in seen if line.startswith('M2:mixed-pressure-refused ')]
            if boundary == [['ublk-write', volumes, files]]:
                enough = v >= 32 and f == v // 8
            elif boundary == [['fuse-write', volumes, files]]:
                enough = v >= 32 and f == v // 8 - 1 and v % 8 == 0
            else:
                enough = not boundary and (v, f) == (4096, 512)
        if not enough:
            raise RuntimeError(f'unexpected pressure boundary: {boundary}, prefix {volumes}/{files}')
        reopen = f'pressure-reopen-{carrier}' if held else 'pressure-reopen'
        cmdline = f'tidefs_pressure={volumes}:{files}'
        markers = (roster, 'M2:mixed-pressure-exact ', 'M2:mixed-clean-export')
        if resize:
            count = int(next(line.removeprefix(provision) for line in seen if line.startswith(provision)))
            if not 0 < count < 1024:
                raise RuntimeError(f'invalid singleton resize pressure catalog: {count}')
            cmdline += f' tidefs_catalog=resize-single-{count}'
            markers += (f'M2:mixed-catalog-cold-exact resize-single-{count}',)
        elif held == 'catalog':
            _, name, count = next(line.split() for line in seen if line.startswith('M2:mixed-catalog-refused-without-writes '))
            if name != ('spare2' if int(count) % 2 else 'spare') or not (0 <= int(count) < 1024):
                raise RuntimeError(f'invalid catalog pressure boundary: {name}, {count}')
            if first:
                if int(count) == 0:
                    raise RuntimeError('no growing rename with both writes held')
                created = int(next(line.split()[1] for line in seen if line.startswith('M2:mixed-create-refused-without-writes ')))
                if not 0 < created < 256:
                    raise RuntimeError(f'invalid held catalog creation count: {created}')
                name = f'both-{name}-{created}'
                markers += (f'M2:mixed-both-exact {first}',)
            elif synced[4:] != ['write-refused']:
                raise RuntimeError(f'expected sibling write refusal, saw {synced}')
            cmdline += f' tidefs_catalog={name}'
            markers += (f'M2:mixed-catalog-cold-exact {name}',)
        elif held == 'property':
            _, selected, attempts = next(line.split() for line in seen if line.startswith('M2:mixed-property-refused-without-writes '))
            if selected not in ('2', '3') or not (0 <= int(attempts) < 1024) or synced[4:] != ['write-refused']:
                raise RuntimeError(f'invalid Pool property pressure boundary: {selected}, {attempts}, {synced}')
            cmdline += f' tidefs_catalog=property-{selected}'
            markers += (f'M2:mixed-catalog-cold-exact property-{selected}',)
        elif held in ('destroy', 'volume-destroy'):
            count = int(next(line.split()[1] for line in seen if line.startswith(f'M2:mixed-{held}-refused-without-writes ')))
            if not (0 <= count < 12) or synced[4:] != ['write-refused']:
                raise RuntimeError(f'invalid {held} pressure boundary: {count}, {synced}')
            cmdline += f' tidefs_catalog={held}-{count}'
            markers += (f'M2:mixed-catalog-cold-exact {held}-{count}',)
            if held == 'volume-destroy':
                markers += ('M2:mixed-volume-destroy-guard-exact',)
        elif held == 'create':
            count = int(next(line.split()[1] for line in seen if line.startswith('M2:mixed-create-refused-without-writes ')))
            expected_stop = 'catalog-refused' if members else 'write-refused'
            if not (0 <= count < 256) or synced[4:] != [expected_stop]:
                raise RuntimeError(f'invalid create pressure boundary: {count}, {synced}')
            cmdline += f' tidefs_catalog=fs-{count}'
            markers += (f'M2:mixed-catalog-cold-exact fs-{count}',)
        elif held == 'snapshot':
            expected_stop = 'catalog-refused' if members else 'write-refused'
            count = int(next(line.split()[1] for line in seen if line.startswith('M2:mixed-snapshot-refused-without-writes ')))
            if not (0 <= count < 256) or synced[4:] != [expected_stop]:
                raise RuntimeError(f'invalid snapshot pressure boundary: {count}, {synced}')
            cmdline += f' tidefs_catalog=snap-{count}'
            markers += (f'M2:mixed-catalog-cold-exact snap-{count}',)
        elif held == 'filesystem-snapshot':
            prefix = 'M2:mixed-filesystem-snapshot-refused-without-writes '
            count = int(next(line.split()[1] for line in seen if line.startswith(prefix)))
            if not (0 <= count < 256):
                raise RuntimeError(f'invalid mounted snapshot pressure boundary: {count}')
            cmdline += f' tidefs_catalog=fs-snap-{count}'
            markers += (f'M2:mixed-catalog-cold-exact fs-snap-{count}',)
        elif held == 'resize':
            cmdline += ' tidefs_catalog=resize'
            markers += ('M2:mixed-resize-geometry-and-tail-exact',)
        elif held in ('volume', 'clone'):
            expected_stop = 'catalog-refused' if members else 'write-refused'
            prefix = f'M2:mixed-provision-refused-without-writes {held} '
            count = int(next(line.split()[2] for line in seen if line.startswith(prefix)))
            if not (0 <= count < 256) or synced[4:] != [expected_stop]:
                raise RuntimeError(f'invalid {held} pressure boundary: {count}, {synced}')
            cmdline += f' tidefs_catalog=provision-{count}'
            markers += (f'M2:mixed-catalog-cold-exact provision-{count}',)
        reopened = boot(opts, f'mixed-{reopen}:volume-first', disk, expect=markers,
                        members=members, extra_cmdline=cmdline)
        if exact not in reopened:
            raise RuntimeError('the acknowledged mixed prefix changed on reopen')
        return
    if opts.mixed_export:
        mixed_export(opts)
        return
    if opts.volume_snapshot_scrub:
        disk = dst / ('mirror-a.raw' if opts.volume_scrub_mirror else 'singleton.raw')
        members = (dst / 'mirror-b.raw',) if opts.volume_scrub_mirror else ()
        for member in (disk, *members):
            with member.open('xb') as image:
                image.truncate(128 << 20)
        def scrub_boot(arm, fault=''):
            markers = (f'M2:volume-snapshot-scrub-{arm}-standalone',
                       f'M2:volume-snapshot-scrub-{arm}-fuse')
            if members:
                markers += (f'M2:mirror-scrub-scopes-{arm}-attached',
                            f'M2:mirror-scrub-scopes-{arm}-detached')
                if arm == 'seed':
                    markers += ('M2:snapshot-scrub-scope-refused-exact',)
            boot(opts, f'volume-fence-snapshot-scrub-{arm}', disk, expect=markers,
                 members=members, extra_cmdline=fault)
        scrub_boot('seed')
        # Locate the exact payload on every member before damaging one copy.
        import mmap
        faults = [('damaged', b'G', False)]
        if opts.volume_scrub:
            faults.append(('live-damaged', b'M', False))
            if not members:
                faults.extend((('retained-receipt-damaged', b'G', True),
                               ('live-receipt-damaged', b'M', True)))
        for arm, value, receipt in faults:
            locations = {}
            for member in (disk, *members):
                with member.open('rb') as image, mmap.mmap(image.fileno(), 0, access=mmap.ACCESS_READ) as media:
                    needle = value * 4096
                    offset = media.find(needle)
                    if offset < 0 or media.find(needle, offset + 1) != -1:
                        raise RuntimeError(f'{arm}: payload does not have one exact location on {member.name}')
                    if receipt:
                        # Match the raw payload header to the logical key in
                        # one ordinary placement receipt. Do not select by
                        # magic alone or modify a canonical selector/receipt.
                        header = media[offset - 96:offset]
                        if (header[:8] != b'VLOSREC1' or header[15] != 0
                                or int.from_bytes(header[24:32], 'little') != len(needle)):
                            raise RuntimeError(f'{arm}: target is not an exact payload frame')
                        key = header[56:88]
                        encoded = b'TFSPRC3\0' + key
                        target = media.find(encoded)
                        receipt_header = media[target - 96:target]
                        if (target < 96 or media.find(encoded, target + 1) != -1
                                or receipt_header[:8] != b'VLOSREC1' or receipt_header[15] != 0
                                or receipt_header[56:64] != b'TFSPRCPT'
                                or int.from_bytes(receipt_header[24:32], 'little') <= 76):
                            raise RuntimeError(f'{arm}: could not isolate one ordinary receipt frame')
                        offset = target + 76
                    else:
                        offset += 2048
                    locations[member] = (offset, media[offset])
            # Exercise either member as the damaged copy, one object at a time.
            member = members[0] if members and arm == 'live-damaged' else disk
            offset, original = locations[member]
            if receipt:
                # Cold import already refuses bad placement receipts. Inject
                # only after the current owner has opened the healthy Pool.
                scrub_boot(arm, f'tidefs_scrub_fault={offset}:{original}')
                continue
            with member.open('r+b') as image:
                image.seek(offset)
                image.write(bytes([original ^ 1]))
                image.flush()
                os.fsync(image.fileno())
            scrub_boot(arm)
            with member.open('r+b') as image:
                image.seek(offset)
                image.write(bytes([original]))
                image.flush()
                os.fsync(image.fileno())
        return
    if opts.ordinary_ublk_queue_loss:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(64 << 20)
        if opts.ordinary_ublk_queue_loss == 'baseline':
            boot(opts, 'queue-loss-baseline', disk,
                 expect=('M2:queue-poll-fault-armed', 'M2:synchronous-delete-with-opener'))
        elif opts.ordinary_ublk_queue_loss.startswith('stop-'):
            arm = opts.ordinary_ublk_queue_loss
            marker = ('M2:dead-slot-left-after-named-detach' if arm == 'stop-baseline'
                      else 'M2:failed-close-reported-with-opener')
            boot(opts, f'queue-loss-{arm}', disk,
                 expect=('M2:named-detach-worker-held', 'M2:queue-poll-fault-armed',
                         'M2:old-descriptor-fenced', marker))
            boot(opts, 'queue-loss-cold', disk,
                 expect=('M2:cold-live-file-and-entire-volume-exact',))
        else:
            boot(opts, 'queue-loss-check', disk,
                 expect=('M2:queue-poll-fault-armed', 'M2:old-descriptor-fenced',
                         'M2:failed-close-reported-with-opener'))
            boot(opts, 'queue-loss-cold', disk,
                 expect=('M2:cold-live-file-and-entire-volume-exact',))
        return
    if opts.ordinary_ublk_startup:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        if opts.ordinary_ublk_startup in ('released-record', 'released-record-blocked'):
            other = dst / 'unrelated.raw'
            with other.open('xb') as image:
                image.truncate(128 << 20)
            blocked = opts.ordinary_ublk_startup == 'released-record-blocked'
            result = 'old-retry-blocked' if blocked else 'reopened-exact'
            boot(opts, f'volume-fence-startup-{opts.ordinary_ublk_startup}', disk, members=(other,),
                 expect=('M2:ublk-shutdown-cut-after-claim-release',
                         'M2:ublk-shutdown-refused-occupied-slot-without-change',
                         f'M2:ublk-shutdown-{result}'))
            if not blocked:
                boot(opts, 'volume-fence-startup-released-record-cold', disk,
                     expect=('M2:ublk-shutdown-fuse-reopened-exact',))
            return
        if opts.ordinary_ublk_startup == 'cross-name':
            boot(opts, 'volume-fence-startup-cross-name-cut', disk,
                 cut_when=('M2:ublk-cross-name-seed-acked',))
            boot(opts, 'volume-fence-startup-cross-name-reopen', disk,
                 expect=('M2:ublk-cross-name-refused-no-media-change',
                         'M2:ublk-cross-name-reopened-exact'))
            return
        if opts.ordinary_ublk_startup == 'no-safe-stop':
            boot(opts, 'volume-fence-startup-no-safe-stop', disk,
                 expect=('M2:ublk-standalone-no-safe-stop', 'M2:ublk-mounted-no-safe-stop'),
                 forbid=('M2:ublk-unsafe-attach-started',))
            boot(opts, 'volume-fence-startup-no-safe-stop-reopen', disk,
                 expect=('M2:ublk-no-safe-stop-fuse-reopened-exact',))
            return
        if opts.ordinary_ublk_startup == 'host-refused':
            boot(opts, 'volume-fence-startup-host-refused', disk,
                 expect=('M2:ublk-host-refused-without-custody', 'M2:ublk-host-retry-exact'))
            return
        if opts.ordinary_ublk_startup in ('queue-refused', 'queue-open-refused', 'allocation-refused'):
            marks = ('M2:ublk-invalid-queue-left-pool-unchanged',
                     'M2:ublk-standalone-kernel-shape-released',
                     'M2:ublk-mounted-kernel-shape-refused-and-removed',
                     'M2:ublk-mounted-invalid-queue-and-retry-exact',
                     'M2:ublk-queue-retry-reopened-exact')
            if opts.ordinary_ublk_startup == 'queue-open-refused':
                marks += ('M2:ublk-named-queue-open-injected ',
                          'M2:ublk-named-queue-open-refused-and-removed',
                          'M2:ublk-named-queue-open-honest-error-and-clean-export')
            if opts.ordinary_ublk_startup == 'allocation-refused':
                marks += ('M2:ublk-named-allocation-lock-refused',
                          'M2:ublk-named-slot-pin-injected ',
                          'M2:ublk-named-slot-pin-refused-and-removed',
                          'M2:ublk-named-allocation-honest-errors-and-exact-reopen')
            boot(opts, f'volume-fence-startup-{opts.ordinary_ublk_startup}', disk, expect=marks)
            return
        markers = ['M2:ublk-startup-owner-killed-before-slot']
        if opts.ordinary_ublk_startup == 'blocked':
            markers.append('M2:ublk-startup-old-retry-blocked')
        else:
            markers.extend(('M2:ublk-startup-wrong-name-preserved-before-slot',
                            'M2:ublk-startup-recovered-before-slot',
                            'M2:ublk-startup-owner-killed-after-start',
                            'M2:ublk-startup-wrong-name-preserved-after-start',
                            'M2:ublk-startup-recovered-after-start'))
        boot(opts, f'volume-fence-startup-{opts.ordinary_ublk_startup}', disk, expect=markers)
        return
    if opts.ordinary_ublk_siblings in MIRROR_CEILING_MODES:
        disk, peer = (dst / f'ceiling-{name}.raw' for name in ('left', 'right'))
        for path in (disk, peer):
            with path.open('xb') as image:
                image.truncate(128 << 20)
        read_only_case = opts.ordinary_ublk_siblings != 'mirror-ceiling'
        mounted = opts.ordinary_ublk_siblings == 'mirror-ceiling-mounted'
        owner = 'mounted-' if mounted else ''
        fault = owner + ('fault-readonly' if read_only_case else 'fault')
        boot(opts, f'volume-fence-siblings-ceiling-{fault}', disk, members=(peer,),
             expect=('M2:mirror-ceiling-second-append-held',),
             cut_when=('M2:ublk-dsync-write-eio',))
        if read_only_case:
            mode = 'readonly' if mounted else opts.ordinary_ublk_siblings.removeprefix('mirror-ceiling-')
            def digests():
                result = []
                for path in (disk, peer):
                    with path.open('rb') as image:
                        result.append(hashlib.file_digest(image, 'sha256').digest())
                return result

            before = digests()
            mark = ('mirror-ceiling-readonly-refused' if mode.endswith('-refusal')
                    else 'mirror-ceiling-readonly-exact-and-exported')
            boot(opts, f'volume-fence-siblings-ceiling-{mode}', disk,
                 members=(peer,), expect=(f'M2:{mark}',))
            if before != digests():
                raise SystemExit('read-only attach changed a mirror member')
            print('both mirror member images unchanged', flush=True)
            if mode.endswith('-refusal'):
                return
            if mounted:
                boot(opts, 'volume-fence-siblings-ceiling-mounted-readonly', disk, members=(peer,),
                     expect=('M2:mirror-ceiling-mounted-readonly-exact-and-exported',))
                if before != digests():
                    raise SystemExit('read-only mounted import changed a mirror member')
                print('both mounted mirror member images unchanged', flush=True)
        boot(opts, f'volume-fence-siblings-ceiling-{owner}repair-cut', disk, members=(peer,),
             cut_when=('M2:mirror-ceiling-repair-sync-held',))
        boot(opts, f'volume-fence-siblings-ceiling-{owner}reopen', disk, members=(peer,),
             expect=('M2:mirror-ceiling-cold-prior-exact', 'M2:mirror-ceiling-new-write-acked'))
        boot(opts, f'volume-fence-siblings-ceiling-{owner}check-next', disk, members=(peer,),
             expect=('M2:mirror-ceiling-cold-successor-exact',))
        return

    if opts.ordinary_ublk_siblings == 'dsync':
        for arm, result, opposite in (('fault', 'eio', 'acked'), ('healthy', 'acked', 'eio')):
            disk = dst / f'dsync-{arm}.raw'
            with disk.open('xb') as image:
                image.truncate(128 << 20)
            boot(opts, f'volume-fence-siblings-dsync-{arm}', disk,
                 expect=('M2:ublk-dsync-member-sync-held',),
                 cut_when=(f'M2:ublk-dsync-write-{result}',),
                 forbid=(f'M2:ublk-dsync-write-{opposite}',))
            boot(opts, f'volume-fence-siblings-dsync-reopen-{arm}', disk,
                 expect=('M2:ublk-dsync-cold-exact',))
        return

    if opts.ordinary_ublk_siblings:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate((8 if opts.ordinary_ublk_siblings == 'space' else 128) << 20)
        if opts.ordinary_ublk_siblings == 'admin-close':
            boot(opts, 'volume-fence-siblings-admin-close', disk,
                 expect=('M2:standalone-held-admin-retained-claim',
                         'M2:standalone-admin-close-reopened-exact'))
        elif opts.ordinary_ublk_siblings == 'space':
            boot(opts, 'volume-fence-siblings-space-cut', disk,
                 cut_when=('M2:standalone-sparse-batch-acked',))
            boot(opts, 'volume-fence-siblings-space-reopen', disk,
                 expect=('M2:standalone-sparse-batch-cold-exact',))
        elif opts.ordinary_ublk_siblings in ('group-cut', 'group-mirror-cut'):
            mirror = opts.ordinary_ublk_siblings == 'group-mirror-cut'
            members = ()
            mode = 'volume-fence-siblings-group'
            if mirror:
                peer = dst / 'mirror.raw'
                with peer.open('xb') as image:
                    image.truncate(disk.stat().st_size)
                members = (peer,)
                mode += '-mirror'
            paths = (disk, *members)
            markers = tuple(f'M2:group-pair-predecessor-{i} ' for i in range(len(paths)))
            lines = boot(opts, f'{mode}-cut', disk, members=members,
                         cut_when=('M2:group-pair-acked',),
                         expect=(*markers, 'M2:group-pair-no-early-reply'))
            for path, marker in zip(paths, markers):
                (predecessor,) = (int(line[len(marker):]) for line in lines if line.startswith(marker))
                with path.open('rb') as raw:
                    choices = [os.pread(raw.fileno(), RAW_CHOICE_BYTES, offset)
                               for offset in (282624, 286720, 290816)]
                after = int.from_bytes(choices[0][:8], 'little')
                if (not all(len(choice) == RAW_CHOICE_BYTES and choice == choices[0] for choice in choices)
                        or not any(choices[0][8:16]) or after != predecessor + 1):
                    raise RuntimeError(f'{path.name}: grouped FLUSH must select exactly one successor: '
                                       f'{predecessor} -> {after}')
                print(f'M2:group-pair-selected {path.name} {predecessor} -> {after}', flush=True)
            boot(opts, f'{mode}-reopen', disk, members=members,
                 expect=('M2:group-pair-cold-exact',))
        elif opts.ordinary_ublk_siblings == 'close-error':
            boot(opts, 'volume-fence-siblings-fault', disk,
                 expect=('M2:mixed-drain-member-sync-injected ',
                         'M2:standalone-sibling-close-failure-active'))
            boot(opts, 'volume-fence-siblings-fault-reopen', disk,
                 expect=('M2:standalone-siblings-cold-exact',))
        else:
            boot(opts, 'volume-fence-siblings-loss', disk,
                 expect=('M2:standalone-siblings-busy-nondestructive',
                         'M2:ublk-retired-descriptor-refused',
                         'M2:standalone-sibling-served-during-signal',
                         'M2:standalone-siblings-recovery-exact'))
            boot(opts, 'volume-fence-siblings-final', disk,
                 expect=('M2:standalone-siblings-cold-exact',))
        return
    if opts.ordinary_ublk_status:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, f'volume-fence-status-{opts.ordinary_ublk_status}', disk,
             expect=(f'M2:ublk-status-{opts.ordinary_ublk_status}-while-held',
                     'M2:ublk-status-fresh-and-reopened'))
        return
    if opts.ordinary_ublk_map:
        disk = dst / 'singleton.raw'
        with disk.open('xb') as image:
            image.truncate(128 << 20)
        boot(opts, 'volume-fence-map-cut', disk, cut_when=('M2:ublk-volume-map-grow-acked',))
        boot(opts, 'volume-fence-map-reopen', disk, cut_when=('M2:ublk-volume-map-zeroout-acked',))
        boot(opts, 'volume-fence-map-zeroout-reopen', disk, expect=('M2:ublk-volume-map-exact',))
        return
    if opts.ordinary_ublk_fence:
        ordinary_ublk_fence(opts)
        return
    if opts.mixed_mirror:
        mixed_mirror(opts)
        return
    if opts.ordinary_fuse:
        if opts.ordinary_first_publication:
            ordinary_first_publication(opts)
        elif receipt_damage or opts.ordinary_fuse_choice_loss:
            ordinary_receipt_damage(opts, choice_loss=opts.ordinary_fuse_choice_loss)
        else:
            ordinary_fuse(opts)
        return
    disk = dst / 'member-state.raw'
    with disk.open('xb') as image:
        image.truncate(64 * 1024 * 1024)
    sp.run(['mkfs.ext4', '-q', '-F', disk], check=True)
    external = ''
    selected = ()
    nvme_serial = None
    refusal_inputs = []
    if opts.external_boot == 'rehearse':
        scratch_uuid = uuid.UUID(sp.check_output(
            ['blkid', '-p', '-s', 'UUID', '-o', 'value', disk], text=True).strip())
        nvme_serial = 'tidefs-m2-scratch'
        clone_serial = 'tidefs-m2-clone'
        device = '/dev/nvme0n1'
        wwid = f'nvme.1b36-{nvme_serial.encode().hex()}-{b"QEMU NVMe Ctrl".hex()}-00000001'
        wwid_arg = f'tidefs_m2_nvme_wwid={wwid}'
        external = f'tidefs_m2_device={device} tidefs_m2_uuid={scratch_uuid} {wwid_arg}'
        selected = (f'M2:scratch-selected {device} {scratch_uuid} {wwid}',)
        bad_uuid = uuid.UUID(int=scratch_uuid.int ^ 1)
        clone = dst / 'wrong-namespace-clone.raw'
        shutil.copyfile(disk, clone)

        def digest(image):
            with image.open('rb') as f:
                return hashlib.file_digest(f, 'sha256').digest()

        def preflight(name, expected_hash):
            boot(opts, 'preflight', disk, console=name, nvme_serial=nvme_serial,
                 extra_cmdline=external, expect=(*selected, 'M2:preflight-unmounted'),
                 forbid=('M2:rename-acked', 'M2:flush-acked', 'M2:verified'))
            if digest(disk) != expected_hash:
                raise RuntimeError(f'{name}: scratch media changed during no-mount preflight')
            refusal_inputs.append(dst / f'{name}.console')

        before = digest(disk)
        if digest(clone) != before:
            raise RuntimeError('wrong-namespace: clone does not match the scratch image')
        cases = (
            ('wrong-uuid', disk, nvme_serial, device, bad_uuid, wwid_arg, 'device-or-filesystem'),
            ('wrong-device', disk, nvme_serial, '/dev/nvme0n2', scratch_uuid, wwid_arg, 'device-or-filesystem'),
            ('missing-namespace', disk, nvme_serial, device, scratch_uuid, '', 'missing-nvme-wwid'),
            ('zero-namespace', disk, nvme_serial, device, scratch_uuid,
             f'tidefs_m2_nvme_wwid=uuid.{uuid.UUID(int=0)}', 'invalid-nvme-wwid'),
            ('wrong-namespace', clone, clone_serial, device, scratch_uuid, wwid_arg, 'nvme-wwid-mismatch'),
        )
        for name, image, attached, path, supplied, wwid_option, reason in cases:
            boot(opts, 'write', image, console=name, exit_status=3, nvme_serial=attached,
                 extra_cmdline=f'tidefs_m2_device={path} tidefs_m2_uuid={supplied} {wwid_option}',
                 expect=(f'M2:scratch-refused {reason}',),
                 forbid=('M2:scratch-selected', 'M2:rename-acked', 'M2:flush-acked'))
            if digest(image) != before:
                raise RuntimeError(f'{name}: scratch media changed during refusal')
            refusal_inputs.append(dst / f'{name}.console')
        if digest(disk) != before or digest(clone) != before:
            raise RuntimeError('scratch or cloned media changed during refusal controls')
        refusal_inputs.append(clone)
        preflight('preflight-fresh', before)
    if opts.owner_loss:
        boot(opts, 'owner-loss', disk, expect=(
            'M2:owner-loss-pending fuse', 'M2:owner-loss-client fuse result=-1 ', 'M2:owner-loss-recovered fuse',
            'M2:owner-loss-pending ublk', 'M2:owner-loss-client ublk result=-1 ', 'M2:owner-loss-recovered ublk',
        ))
        with (dst / 'sha256.txt').open('x') as out:
            inputs = [opts.cli, opts.kernel, dst / 'owner-loss.console']
            if isinstance(opts.ublk, Path):
                inputs.append(opts.ublk)
            for image in inputs:
                with image.open('rb') as f:
                    print(hashlib.file_digest(f, 'sha256').hexdigest(), image, file=out)
        return
    boot(opts, 'write', disk, cut_when=('M2:rename-acked', 'M2:flush-acked'),
         expect=selected, extra_cmdline=external, nvme_serial=nvme_serial)
    shutil.copyfile(disk, dst / 'after-ack-cut.raw')
    boot(opts, 'torn', disk, cut_when=('M2:torn-files ', 'M2:torn-volume '),
         expect=selected, extra_cmdline=external, nvme_serial=nvme_serial)
    shutil.copyfile(disk, dst / 'after-torn-cut.raw')
    if opts.external_boot == 'rehearse':
        preflight('preflight-after-torn', digest(dst / 'after-torn-cut.raw'))
    boot(opts, 'verify', disk, expect=(*selected, 'M2:rename-recovered', 'M2:volume-recovered', 'M2:verified'),
         extra_cmdline=external, nvme_serial=nvme_serial)
    boot(opts, 'corrupt', disk,
         expect=(*selected, 'M2:corrupted-byte=', 'M2:corrupt-read-eio',
                 'M2:fuse-corrupt-refused --read-only', 'M2:fuse-corrupt-refused --canonical-edit',
                 'M2:corruption-denied',
                 'M2:volume-corrupted-byte=', 'M2:volume-corrupt-read-eio', 'M2:volume-corruption-denied'),
         extra_cmdline=external, nvme_serial=nvme_serial)
    with (dst / 'sha256.txt').open('x') as out:
        inputs = [opts.cli, opts.kernel, dst / 'after-ack-cut.raw', dst / 'after-torn-cut.raw', *refusal_inputs]
        if isinstance(opts.ublk, Path):
            inputs.append(opts.ublk)
        for image in inputs:
            with image.open('rb') as f:
                print(hashlib.file_digest(f, 'sha256').hexdigest(), image, file=out)


if __name__ == '__main__':
    main()
