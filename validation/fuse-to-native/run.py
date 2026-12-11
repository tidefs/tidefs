#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify a canonical native handoff and bounded overwrite in disposable Linux."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess as sp
import tempfile
import time

HERE = Path(__file__).resolve().parent


def stage(opts, dst):
    runtime = runpy.run_path(str(HERE.parent / 'power-cut' / 'run.py'))['elf_runtime_paths']
    with tempfile.TemporaryDirectory(prefix='initrd-', dir=dst) as tmp:
        out = Path(tmp)
        for name in ('bin', 'dev', 'proc', 'sys', 'work', 'mnt', 'native', 'etc'):
            (out / name).mkdir()
        for candidate, name in [(opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'),
                                (opts.module, 'vfs.ko'), (HERE / 'init', 'init')]:
            shutil.copyfile(candidate, out / name)
            (out / name).chmod(0o755)
        (out / 'bin/sh').symlink_to('busybox')
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                HERE / 'canonical-mount.c', '-o',
                out / 'bin' / 'canonical-mount'], check=True)
        sp.run(['cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-static',
                HERE / 'corrupt.c', '-o', out / 'bin' / 'corrupt'], check=True)
        if opts.native_syncfs_fence:
            for source, name in (('raw-corrupt.c', 'raw-corrupt'), ('syncfs.c', 'syncfs-probe')):
                sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                        HERE / source, '-o', out / 'bin' / name], check=True)
        if opts.native_overwrite:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE / 'overwrite.c', '-o', out / 'bin' / 'overwrite'], check=True)
        if opts.native_truncate:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE / 'truncate.c', '-o', out / 'bin' / 'resize-probe'], check=True)
        if opts.native_extend:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE / 'extend.c', '-o', out / 'bin' / 'extend-probe'], check=True)
        if opts.native_links:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE / 'links.c', '-o', out / 'bin' / 'links-probe'], check=True)
        if opts.native_create:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE / 'create.c', '-o', out / 'bin' / 'create-probe'], check=True)
        if opts.native_append:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static', '-pthread',
                    HERE / 'append.c', '-o', out / 'bin' / 'append-probe'], check=True)
        if opts.native_rename:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE / 'rename.c', '-o', out / 'bin' / 'rename-probe'], check=True)
        if opts.neighbor_ublk is not None:
            (out / 'neighbor-ublk').touch()
            if opts.neighbor_ublk != 'builtin':
                shutil.copyfile(opts.neighbor_ublk, out / 'ublk.ko')
            for name in ('indexed', 'damage'):
                sp.run(['cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-static',
                        HERE.parent / 'ublk-to-native' / (name + '.c'), '-o', out / 'bin' / name], check=True)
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


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'kernel', 'busybox', 'module', 'artifacts'):
        p.add_argument(name, type=lambda s: Path(s).resolve())
    p.add_argument('--accel', choices=('kvm', 'tcg'), default='tcg')
    p.add_argument('--neighbor-ublk', type=lambda s: s if s == 'builtin' else Path(s).resolve(),
                   help="exercise a populated indexed neighbor using the given ublk module or 'builtin'")
    p.add_argument('--native-extend', action='store_true',
                   help='extend native files with positioned writes and cold-reopen the exact bytes')
    p.add_argument('--native-links', action='store_true',
                   help='link and unlink through native VFS and cold-reopen the exact remaining namespace')
    p.add_argument('--native-create', action='store_true',
                   help='create regular files in native VFS and cold-reopen their exact identities')
    p.add_argument('--native-append', action='store_true',
                   help='race two native appends, check short writes and cold-reopen the exact bytes')
    p.add_argument('--native-rename', action='store_true',
                   help='rename, replace and exchange inodes, then cold-reopen the exact namespace')
    p.add_argument('--native-truncate', action='store_true',
                   help='truncate and re-extend a linked file, then cold-reopen the exact bytes')
    p.add_argument('--native-overwrite', action='store_true',
                   help='cut the VM after an acknowledged native overwrite and reopen via FUSE')
    p.add_argument('--native-syncfs-fence', action='store_true',
                   help='require syncfs to report a native writer fence after selected-frame corruption')
    p.add_argument('--descriptor-cut', choices=('backup', 'primary'),
                   help='hold a descriptor write below the guest, kill QEMU and reopen read-only')
    p.add_argument('--native-takeover', action='store_true',
                   help='resume through native VFS after --descriptor-cut without writable FUSE')
    p.add_argument('--cut-recovery', action='store_true',
                   help='interrupt native takeover before its lower primary descriptor write')
    p.add_argument('--handback', action='store_true',
                   help='repair/take over after --descriptor-cut and cut a second acknowledged write')
    opts = p.parse_args()
    if opts.native_rename and (opts.handback or opts.native_takeover):
        p.error('rename descriptor cuts support pinned read-only reopen, not overwrite takeover')
    if (opts.handback or opts.native_takeover) and not opts.descriptor_cut:
        p.error('--handback and --native-takeover require --descriptor-cut')
    if opts.cut_recovery and not opts.native_takeover:
        p.error('--cut-recovery requires --native-takeover')
    if opts.handback and opts.native_takeover:
        p.error('select one recovery path')
    if sum(map(bool, (opts.native_extend, opts.native_links, opts.native_create, opts.native_append,
                     opts.native_rename and not opts.descriptor_cut, opts.native_truncate,
                     opts.native_overwrite, opts.native_syncfs_fence, opts.descriptor_cut))) > 1:
        p.error('select one native validation profile')
    if opts.descriptor_cut or opts.native_truncate or opts.native_rename or opts.native_append or opts.native_create or opts.native_links or opts.native_extend:
        opts.native_overwrite = True
    if opts.native_overwrite and opts.neighbor_ublk is None:
        p.error('--native-overwrite also requires --neighbor-ublk')
    dst = opts.artifacts
    if ',' in str(dst):
        p.error('QEMU disk path cannot contain a comma')
    os.umask(0o077)
    dst.mkdir(mode=0o700)
    stage(opts, dst)
    disk = dst / 'scratch.raw'
    with disk.open('xb') as image:
        image.truncate(64 * 1024 * 1024)
    sp.run(['mkfs.ext4', '-q', '-F', *(['-b', '4096'] if opts.descriptor_cut or opts.native_syncfs_fence else []), disk], check=True)
    console = dst / 'console'
    start = time.monotonic()
    argv = ['qemu-system-x86_64', '-machine', f'q35,accel={opts.accel}',
            '-cpu', 'host' if opts.accel == 'kvm' else 'max', '-smp', '2', '-m', '768',
            '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
            '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel,
            '-initrd', dst / 'boot.cpio.gz', '-append', 'console=ttyS0 rdinit=/init loglevel=5 panic=-1',
            '-drive', f'if=none,id=member,format=raw,file={disk},cache=none',
            '-device', 'virtio-blk-pci,drive=member,serial=tidefs-m3-scratch']
    if opts.native_syncfs_fence:
        command_line = argv.index('-append') + 1
        argv[command_line] += ' tidefs_native=syncfs-fence'
    if opts.native_overwrite:
        command_line = argv.index('-append') + 1
        argv[command_line] += ' tidefs_native=overwrite'
        if opts.native_truncate:
            argv[command_line] += ' tidefs_native_resize=1'
        if opts.native_rename:
            argv[command_line] += ' tidefs_native_rename=1'
        if opts.native_append:
            argv[command_line] += ' tidefs_native_append=1'
        if opts.native_create:
            argv[command_line] += ' tidefs_native_create=1'
        if opts.native_links:
            argv[command_line] += ' tidefs_native_links=1'
        if opts.native_extend:
            argv[command_line] += ' tidefs_native_extend=1'
        expected = ['M3:native-writer-excludes-hard-link-open']
        if opts.descriptor_cut:
            from cut_disk import cut, inspect

            argv[command_line] += ' tidefs_native_hold=1'
            target = 1 if opts.descriptor_cut == 'backup' else 2
            ready = ('M3:native-replacement-ready' if opts.native_rename
                     else 'M3:native-ready-for-lower-cut')
            before, writes = cut(argv, dst, disk, target, ready.encode())
            digest = inspect(dst, disk, before, writes, target)
            argv[command_line] += f' tidefs_native_cut={opts.descriptor_cut} tidefs_expected={digest}'
            expected += [ready, 'M3-host: cut before lower descriptor write']
        else:
            cut_at_ack = runpy.run_path(str(HERE.parent / 'ublk-to-native' / 'run.py'))['cut_at_ack']
            ack = 'M3:native-truncate-fsynced' if opts.native_truncate else 'M3:native-overwrite-fsynced'
            if opts.native_rename:
                ack = 'M3:native-rename-fsynced'
            if opts.native_append:
                ack = 'M3:native-append-fsynced'
            if opts.native_create:
                ack = 'M3:native-create-fsynced'
            if opts.native_links:
                ack = 'M3:native-links-fsynced'
            if opts.native_extend:
                ack = 'M3:native-extend-fsynced'
            cut_at_ack(argv, dst / 'write-cut.console', ack.encode(),
                       event_label=b'M3-host: SIGKILL QEMU after native file fsync')
            expected.append(ack)
        cut_log = (dst / 'write-cut.console').read_text(errors='replace')
        if any(cut_log.splitlines().count(marker) != 1 for marker in expected):
            raise SystemExit(f'native overwrite missing a marker: {expected}')
        if opts.descriptor_cut and any(marker in cut_log for marker in (
                'M3:native-overwrite-fsynced', 'M3:native-replacement-returned',
                'M3:native-rename-fsynced')):
            raise SystemExit('guest acknowledged a mutation despite the lower cut')
        if any(bad in cut_log for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall', 'M3:exit=')):
            raise SystemExit('kernel failure or clean exit instead of an abrupt cut')
        argv[command_line] = argv[command_line].replace('=overwrite', '=recover')
        if opts.native_append:
            order = [line[-1] for line in cut_log.splitlines() if line in ('M3:append-order=A', 'M3:append-order=B')]
            if len(order) != 1:
                raise SystemExit('missing append order in pre-cut console')
            argv[command_line] += f' tidefs_append_order={order[0]}'
        if opts.native_create:
            inodes = re.findall(r'^M3:birth-inodes=([0-9]+),([0-9]+)$', cut_log, re.MULTILINE)
            if len(inodes) != 1:
                raise SystemExit('missing birth identities in pre-cut console')
            born, empty = inodes[0]
            argv[command_line] += f' tidefs_birth_a={born} tidefs_birth_b={empty}'
        if opts.native_links:
            inodes = re.findall(r'^M3:linked-inode=([0-9]+)$', cut_log, re.MULTILINE)
            if len(inodes) != 1:
                raise SystemExit('missing linked inode in pre-cut console')
            argv[command_line] += f' tidefs_linked_ino={inodes[0]}'
    with console.open('xb') as log:
        sp.run(argv, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, timeout=100, check=True)
    lines = console.read_text(errors='replace').splitlines()
    markers = ('M3:stale-digest-refused', 'M3:absent-dataset-refused', 'M3:active-writer-refused',
               'M3:native-reopened-with-hard-link-and-immutable-backing',
               'M3:unselected-reachable-corruption-refused', 'M3:reachable-corruption-refused', 'M3:exit=0')
    markers += ('M3:created-neighbor-volume',)
    if opts.neighbor_ublk is not None:
        markers += ('M3:ublk-indexed-neighbor-verified', 'M3:unselected-volume-corruption-refused')
    if opts.native_syncfs_fence:
        markers = ('M3:clean-file-fsync-and-syncfs-confirmed',
                   'M3:damaged-selected-frame-below-mounted-writer',
                   'M3:read-corruption-fenced-native-writer',
                   'M3:file-fsync-reported-native-fence',
                   'M3:syncfs-reported-native-fence',
                   'M3:fuse-reopened-exact-bytes-after-restored-damage', 'M3:exit=0')
    if opts.native_overwrite:
        markers = ('M3:fuse-recovered-native-overwrite-and-hard-link', 'M3:exit=0')
    if opts.native_truncate:
        markers = ('M3:fuse-recovered-native-truncate', 'M3:exit=0')
    if opts.native_rename:
        markers = ('M3:fuse-recovered-native-rename', 'M3:exit=0')
    if opts.native_append:
        markers = ('M3:fuse-recovered-native-append', 'M3:exit=0')
    if opts.native_create:
        markers = ('M3:fuse-recovered-native-create', 'M3:exit=0')
    if opts.native_links:
        markers = ('M3:fuse-recovered-native-links', 'M3:exit=0')
    if opts.native_extend:
        markers = ('M3:fuse-recovered-native-extend', 'M3:exit=0')
    if opts.descriptor_cut:
        recovered = ('M3:fuse-recovered-native-replacement' if opts.native_rename
                     else 'M3:fuse-recovered-selected-bytes-and-hard-link')
        markers = ('M3:exact-root-reopened-read-only', recovered, 'M3:exit=0')
    if (any(lines.count(m) != 1 for m in markers) or
            any(any(bad in line for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall'))
                for line in lines)):
        raise SystemExit(f'native handoff did not pass; see {console}')
    for line in lines:
        if line.startswith('M3:'):
            print(line)
    print(f'fixture boot through shutdown: {time.monotonic() - start:.3f}s')
    with (dst / 'sha256.txt').open('x') as out:
        inputs = [opts.cli, opts.kernel, opts.module, console]
        if opts.native_overwrite:
            inputs.append(dst / 'write-cut.console')
        if opts.descriptor_cut:
            from cut_disk import dump_member

            dump_member(disk, dst / 'reopened.member')
            if (dst / 'reopened.member').read_bytes() != (dst / 'after.member').read_bytes():
                raise SystemExit('cold read-only reopen changed the canonical member')
            inputs.extend(dst / name for name in ('before.member', 'after.member', 'reopened.member'))
        if opts.handback or opts.native_takeover:
            from cut_disk import check_handback

            kernel_args = argv[command_line]
            handback_before = (dst / 'after.member').read_bytes()
            handback_descriptor = writes[0][1]
            handback_target = target
            if opts.cut_recovery:
                from cut_disk import cut, inspect_recovery

                recovery = dst / 'recovery-cut'
                recovery.mkdir()
                argv[command_line] = kernel_args.replace('=recover', '=takeover') + ' tidefs_hold_recovery=1'
                before, recovery_writes = cut(argv, recovery, disk, 3 - target,
                                               b'M3:native-ready-for-recovery-cut')
                recovery_console = recovery / 'write-cut.console'
                log = recovery_console.read_text(errors='replace').splitlines()
                required = ('M3:incomplete-writer-admission-refused', 'M3:wrong-recovery-digest-refused',
                            'M3:native-ready-for-recovery-cut', 'M3-host: cut before lower descriptor write')
                if (any(log.count(marker) != 1 for marker in required) or
                        any(bad in line for line in log for bad in
                            ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall', 'M3:exit=',
                             'M3:native-takeover-preserved-selected-bytes', 'M3:native-handback-fsynced'))):
                    raise SystemExit('recovery cut did not interrupt the takeover before success')
                handback_descriptor = inspect_recovery(recovery, disk, before, handback_before,
                                                       handback_descriptor, recovery_writes, target)
                handback_before = (recovery / 'after.member').read_bytes()
                handback_target = 2
                kernel_args = kernel_args.replace(digest, handback_descriptor[-32:].hex())
                if target == 1:
                    kernel_args = (kernel_args.replace('tidefs_native_cut=backup', 'tidefs_native_cut=primary')
                                   + ' tidefs_recovered_reservation=1')
                argv[command_line] = kernel_args
                reopened = recovery / 'reopen.console'
                with reopened.open('xb') as log:
                    sp.run(argv, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, timeout=100, check=True)
                seen = reopened.read_text(errors='replace').splitlines()
                if (any(seen.count(m) != 1 for m in ('M3:exact-root-reopened-read-only',
                                                    'M3:fuse-recovered-selected-bytes-and-hard-link', 'M3:exit=0')) or
                        any(bad in line for line in seen for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall')) or
                        dump_member(disk, recovery / 'reopened.member') != handback_before):
                    raise SystemExit('read-only reopen after recovery cut did not preserve the exact member and bytes')
                print('M3:recovery-cut-reopened-exact-root-and-bytes')
                inputs.extend([recovery_console, reopened, *(recovery / x for x in
                              ('before.member', 'after.member', 'reopened.member'))])
            mode = 'takeover' if opts.native_takeover else 'handback'
            argv[command_line] = kernel_args.replace('=recover', f'={mode}')
            handback = dst / 'handback-cut.console'
            cut_at_ack = runpy.run_path(str(HERE.parent / 'ublk-to-native' / 'run.py'))['cut_at_ack']
            cut_at_ack(argv, handback, b'M3:native-handback-fsynced',
                       event_label=b'M3-host: SIGKILL QEMU after handback file fsync')
            handback_lines = handback.read_text(errors='replace').splitlines()
            repair = ('M3:descriptor-repair-did-not-clear-abandoned-suffix' if target == 1 else
                      'M3:descriptor-repair-refused-interrupted-rotation')
            expected = ('M3:incomplete-writer-admission-refused', repair,
                        'M3:fuse-takeover-preserved-selected-bytes', 'M3:native-handback-fsynced')
            if opts.native_takeover:
                expected = ('M3:incomplete-writer-admission-refused', 'M3:wrong-recovery-digest-refused',
                            'M3:native-takeover-preserved-selected-bytes', 'M3:native-handback-fsynced')
            if any(bad in line for line in handback_lines
                   for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall', 'M3:exit=')):
                raise SystemExit('kernel failure or clean exit instead of an abrupt recovery cut')
            if any(handback_lines.count(marker) != 1 for marker in expected):
                raise SystemExit(f'handback did not follow required path: {expected}')
            for marker in expected:
                print(marker)
            post = dump_member(disk, dst / 'handback.member')
            root_digest = check_handback(handback_before, post, handback_descriptor, handback_target,
                                        native=opts.native_takeover)
            argv[command_line] = (kernel_args.replace('=recover', '=handback-verify')
                                  .replace(handback_descriptor[-32:].hex() if opts.cut_recovery else digest, root_digest))
            verify = dst / 'handback-verify.console'
            with verify.open('xb') as log:
                sp.run(argv, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, timeout=100, check=True)
            verified = verify.read_text(errors='replace').splitlines()
            if any(verified.count(marker) != 1 for marker in ('M3:cold-handback-verified', 'M3:exit=0')):
                raise SystemExit('handback did not recover exact bytes')
            print('M3:cold-handback-verified')
            if dump_member(disk, dst / 'verified.member') != post:
                raise SystemExit('cold read-only handback verification changed the member')
            inputs.extend([handback, verify, dst / 'handback.member', dst / 'verified.member'])
        if isinstance(opts.neighbor_ublk, Path):
            inputs.append(opts.neighbor_ublk)
        for image in inputs:
            with image.open('rb') as src:
                print(hashlib.file_digest(src, 'sha256').hexdigest(), image, file=out)


if __name__ == '__main__':
    main()
