#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import hashlib
import mmap
import re
import os
import runpy
import shutil
import subprocess as sp
import struct
import time
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from raw_inventory_probe import span_tip

RAW_CHOICE_BYTES = 216
FILESYSTEM_AUTHENTICATED_ROOT_BYTES = 224

symlink_unlink_only = sys.argv[-1] == '--symlink-unlink-only'
times_only = sys.argv[-1] == '--explicit-times-only'
shrink_baseline = sys.argv[-1] == '--shrink-baseline-only'
shrink_only = sys.argv[-1] == '--shrink-only'
extend_baseline = sys.argv[-1] == '--extend-baseline-only'
extend_only = sys.argv[-1] == '--extend-only'
sparse_baseline = sys.argv[-1] == '--sparse-first-baseline-only'
sparse_only = sys.argv[-1] == '--sparse-first-only'
sparse_resize_baseline = sys.argv[-1] == '--sparse-resize-baseline-only'
sparse_resize_only = sys.argv[-1] == '--sparse-resize-only'
hole_write_baseline = sys.argv[-1] == '--hole-write-baseline-only'
hole_write_only = sys.argv[-1] == '--hole-write-only'
truncate_only = hole_write_baseline or hole_write_only or sparse_resize_baseline or sparse_resize_only or extend_baseline or extend_only or sys.argv[-1] == '--truncate-zero-only' or shrink_baseline or shrink_only or sparse_baseline or sparse_only
symlink_only = sys.argv[-1] == '--symlink-only'
admission_only = sys.argv[-1] == '--read-only-admission-only'
owner_output_only = sys.argv[-1] == '--owner-output-only'
live_read_only = sys.argv[-1] == '--live-read-damage-only'
cross_only = sys.argv[-1] == '--cross-rename-only'
dir_move_only = sys.argv[-1] in ('--directory-move-only', '--directory-replacement-only')
dir_replace = sys.argv[-1] == '--directory-replacement-only'
exchange_only = sys.argv[-1] == '--exchange-only'
link_only = sys.argv[-1] == '--hard-link-only'
unlink_only = sys.argv[-1] == '--alias-unlink-only'
sync_growth_only = sys.argv[-1] == '--sync-growth-only'
reuse_empty_only = sys.argv[-1] == '--reuse-empty-only'
reclaim_refusal_only = sys.argv[-1] == '--ingest-reclaim-refusal-only'
full_sync_only = sys.argv[-1] == '--full-sync-only'
read_only_covered_only = sys.argv[-1] == '--read-only-covered-only'
read_only_refusal_only = sys.argv[-1] == '--read-only-prefix-refusal-only'
overwrite_faults_only = sys.argv[-1] == '--overwrite-faults-only'
refill_frontier_only = sys.argv[-1] == '--refill-frontier-only'
read_only_prefix_only = read_only_refusal_only or sys.argv[-1] == '--read-only-prefix-only'
if symlink_only or symlink_unlink_only or times_only or truncate_only or live_read_only or admission_only or cross_only or dir_move_only or exchange_only or link_only or unlink_only or read_only_prefix_only or read_only_covered_only or full_sync_only or sync_growth_only or reuse_empty_only or overwrite_faults_only or refill_frontier_only or reclaim_refusal_only or owner_output_only:
    sys.argv.pop()
if len(sys.argv) not in (8, 9):
    raise SystemExit('usage: run.py source cli kernel vfs busybox work evidence [block] [--read-only-admission-only|--cross-rename-only|--directory-move-only|--directory-replacement-only|--exchange-only|--hard-link-only|--alias-unlink-only|--read-only-prefix-only|--read-only-prefix-refusal-only|--read-only-covered-only|--overwrite-faults-only|--refill-frontier-only|--full-sync-only|--sync-growth-only|--reuse-empty-only|--live-read-damage-only|--symlink-only|--symlink-unlink-only|--explicit-times-only|--truncate-zero-only|--shrink-only|--shrink-baseline-only|--extend-only|--extend-baseline-only|--sparse-first-only|--sparse-first-baseline-only|--sparse-resize-only|--sparse-resize-baseline-only|--ingest-reclaim-refusal-only|--owner-output-only]')
src, cli, kernel, vfs, bb, work, evidence = map(Path, sys.argv[1:8])
block = Path(sys.argv[8]) if len(sys.argv) == 9 else None
init = Path(__file__).with_name('init')
runtime = runpy.run_path(str(src / 'validation/power-cut/run.py'))['elf_runtime_paths']
tree = work / 'init'
for directory in ('bin', 'dev', 'proc', 'sys', 'work', 'run', 'mnt', 'child', 'native', 'etc'):
    (tree / directory).mkdir(parents=True, exist_ok=True)
for source, dest in [(cli, 'bin/tidefsctl'), (bb, 'bin/busybox'), (vfs, 'vfs.ko'), (init, 'init')]:
    shutil.copyfile(source, tree / dest)
    (tree / dest).chmod(0o755)
if block is not None:
    shutil.copyfile(block, tree / 'block.ko')
(tree / 'bin/sh').symlink_to('busybox')
helpers = ('check-root', 'check-sparse', 'check-write', 'check-directory', 'check-growth', 'check-cross', 'check-dir-move', 'check-symlink', 'check-times')
if exchange_only:
    helpers += ('check-exchange',)
if truncate_only:
    helpers += ('check-truncate',)
for helper in helpers:
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            init.with_name(f'{helper}.c'), '-o', tree / 'bin' / helper], check=True)
sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
        init.with_name('fold-cut.c'), '-ldl', '-o', tree / 'fold-cut.so'], check=True)
for library in runtime(cli):
    target = tree / library.relative_to('/')
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(library, target)
    target.chmod(0o755)
archive = work / 'initrd.cpio'
with archive.open('xb') as f:
    names = ['./' + str(p.relative_to(tree)) for p in sorted(tree.rglob('*'))]
    sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=tree,
           input=('\0'.join(names) + '\0').encode(), stdout=f, check=True)
sp.run(['gzip', '-1', archive], check=True)
def boot(disk, shape, phase, evidence_name=None, fault=None, extra="", seconds=100, intervene=None,
         *, writer_fence=None, exchange_digest=None):
    prefix = '' if shape == 'inline' else f'{shape}-'
    console = evidence / f'{prefix}{evidence_name or phase}.console'
    signal = console.with_suffix('.signal')
    signal.touch(exist_ok=False)
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2', '-m', '768',
            '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none', '-monitor', 'none',
            '-serial', 'stdio', '-serial', f'file:{signal}', '-no-reboot', '-kernel', kernel, '-initrd', work / 'initrd.cpio.gz',
            '-append', f'console=ttyS0 rdinit=/init loglevel=5 panic=-1 bdev_allow_write_mounted=0 '
                       f'tidefs_phase={phase} tidefs_shape={shape} {extra}',
            '-drive', f'if=none,id=member,format=raw,file={fault or disk},cache=none,werror=report',
            '-device', 'virtio-blk-pci,drive=member,serial=tfs-m3-named-qa']
    marker = {'cut': 'M3:ordinary-native-write-ack',
              'blockwrite': 'M3:ordinary-block-write-ack',
              'publishfault': 'M3:ordinary-block-publication-fenced',
              'foldcut': 'M3:ordinary-fold-before-head-retire',
              'foldcutclear': 'M3:ordinary-fold-before-intent-clear',
              'foldretire': 'M3:ordinary-foldretire-cut',
              'whole': 'M3:ordinary-whole-cut',
              'wholefold': 'M3:ordinary-wholefold-cut',
              'wholefault': 'M3:ordinary-wholefault-cut',
              'repairwrite': 'M3:ordinary-repairwrite-cut',
              'repairseal': 'M3:ordinary-repairseal-cut',
              'partfault': 'M3:ordinary-partfault-cut',
              'partnext': 'M3:ordinary-partnext-cut',
              'growlive': 'M3:ordinary-growlive-cut',
              'growfault': 'M3:ordinary-growfault-cut',
              'growrepair': 'M3:ordinary-growrepair-cut',
              'dircreate': 'M3:ordinary-dircreate-cut',
              'dirsync': 'M3:ordinary-dirsync-cut',
              'linkupdate': 'M3:ordinary-symlink-update-ack',
              'linkunlink': 'M3:ordinary-symlink-unlink-ack',
              'linkunlinkfault': 'M3:ordinary-symlink-unlink-fenced',
              **{name: f'M3:ordinary-{name}-cut' for name in
                 ('truncateack', 'truncatefault', 'truncateempty', 'truncaterefill')},
              'timewrite': 'M3:ordinary-times-ack',
              'timefault': 'M3:ordinary-times-fenced',
              'crosslive': 'M3:ordinary-crosslive-cut',
              'crossfault': 'M3:ordinary-crossfault-cut',
              'dirmovelive': 'M3:ordinary-dirmovelive-cut',
              'dirmovefault': 'M3:ordinary-dirmovefault-cut',
              'crossrepair': 'M3:ordinary-crossrepair-cut',
        'crosswrite': 'M3:ordinary-crosswrite-cut',
        'crosspending': 'M3:ordinary-crosspending-cut',
              **{name: f'M3:ordinary-{name}-cut' for name in
                 ('crosssync', 'crosssyncfault', 'crosssyncunlink', 'crosssyncrepair', 'crosssyncpending',
                  'crosssyncpendingfault', 'crosssyncpendingrepair', 'crosssyncreuse')},
              'dirfault': 'M3:ordinary-dirfault-cut',
              'dirrepair': 'M3:ordinary-dirrepair-cut',
              'fullsyncforeign': 'M3:ordinary-fullsyncforeign-cut',
              'fullsync': 'M3:ordinary-fullsync-cut',
              'fullsyncfault': 'M3:ordinary-fullsyncfault-cut',
              'metasync': 'M3:ordinary-metasync-cut',
              'metasyncfault': 'M3:ordinary-metasyncfault-cut',
              'metarepair': 'M3:ordinary-metarepair-cut',
              'live': 'M3:ordinary-live-cut',
              'livefault': 'M3:ordinary-livefault-cut',
              'foldretirefault': 'M3:ordinary-foldretirefault-cut',
              'reuseempty': 'M3:ordinary-reuseempty-cut',
              'resumezero': 'M3:ordinary-native-resume-ack',
              'resumeone': 'M3:ordinary-native-resume-ack',
              'overwriterepairfault': 'M3:ordinary-overwrite-repair-fenced',
              'fuseoverwritefault': 'M3:ordinary-fuse-overwrite-repair-fenced',
              'repairwitnessonly': 'M3:ordinary-overwrite-witness-restored',
              'fault': 'M3:ordinary-native-write-fenced',
              'partial': 'M3:ordinary-native-write-fenced'}.get(phase)
    with console.open('xb') as f:
        if exchange_digest is not None:
            assert phase in ('exchangelive', 'exchangefault') and marker is None
            mode = phase.removeprefix('exchange')
            with sp.Popen(args, stdin=sp.PIPE, stdout=f, stderr=sp.STDOUT) as vm:
                def wait_signal(token):
                    deadline = time.monotonic() + seconds
                    while time.monotonic() < deadline and vm.poll() is None:
                        if token in signal.read_bytes().splitlines():
                            return
                        time.sleep(0.02)
                    raise RuntimeError(console.read_text(errors='replace')[-6000:])

                try:
                    wait_signal(b'QA:ready')
                    before = exchange_digest(disk)
                    vm.stdin.write(b'go\n')
                    vm.stdin.flush()
                    wait_signal(b'QA:negative-done')
                    assert exchange_digest(disk) == before
                    vm.stdin.write(b'edit\n')
                    vm.stdin.flush()
                    wait_signal(f'QA:{mode}-done'.encode())
                finally:
                    if vm.poll() is None:
                        vm.kill()
                    vm.wait(timeout=10)
                assert vm.returncode == -9
        elif intervene is not None:
            assert marker is None
            with sp.Popen(args, stdin=sp.PIPE, stdout=f, stderr=sp.STDOUT) as vm:
                try:
                    deadline = time.monotonic() + seconds
                    while time.monotonic() < deadline and vm.poll() is None:
                        if b'M3:frontier-ready\r\n' in signal.read_bytes().splitlines(keepends=True):
                            break
                        time.sleep(0.02)
                    else:
                        raise RuntimeError(console.read_text(errors='replace')[-6000:])
                    intervene()
                    vm.communicate(b'damaged\n', timeout=seconds)
                    assert vm.returncode == 0
                finally:
                    if vm.poll() is None:
                        vm.kill()
                        vm.wait(timeout=10)
        elif marker is None:
            sp.run(args, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT, timeout=seconds, check=True)
        else:
            with sp.Popen(args, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT) as vm:
                try:
                    deadline = time.monotonic() + seconds
                    while time.monotonic() < deadline and vm.poll() is None:
                        if (marker + '\r\n').encode() in signal.read_bytes().splitlines(keepends=True):
                            break
                        time.sleep(0.02)
                    else:
                        raise RuntimeError(console.read_text(errors='replace')[-6000:])
                finally:
                    vm.kill()
                    vm.wait(timeout=10)
    output = console.read_text(errors='replace')
    signals = signal.read_text().splitlines()
    if phase.startswith('dirmove') and phase not in ('dirmoveseed', 'dirmoverefuse'):
        assert re.fullmatch(r'M3:dir-move source=\d+ guard=\d+ victim=\d+', signals[0]), (signals, output[-6000:])
        output += '\n' + signals.pop(0) + '\n'
    if phase.startswith('truncate') and phase != 'truncateseed':
        name = phase.removeprefix('truncate')
        if name.startswith('fuse'):
            name = 'cold' + name[4:]
        err = {'fault': 5, 'refuse': 95}.get(name, 0)
        assert signals and re.fullmatch(rf'LENGTH:{name} errno={err} inode=\d+ guard=\d+', signals[0]), (
            signals, output[-6000:])
        output += '\n' + signals.pop(0) + '\n'
    if phase == 'native':
        assert output.splitlines().count('M3:ordinary-native-mounted-and-read') == 1, output[-6000:]
    if exchange_digest is not None:
        assert len(signals) == 4 and signals[:2] == ['QA:ready', 'QA:negative-done'], signals
        assert re.fullmatch(rf'HELD:{mode} a=\d+ b=\d+ guard=\d+', signals[2]), signals
        assert signals[3] == f'QA:{mode}-done' and 'M3:exit=' not in output, (signals, output[-6000:])
        output += '\n' + signals[2] + '\n'
    elif marker is not None:
        faults = {'publishfault', 'fault', 'partial', 'overwriterepairfault', 'fuseoverwritefault', 'dirfault', 'growfault', 'linkunlinkfault', 'timefault', 'truncatefault',
                  'metasyncfault', 'fullsyncfault', 'livefault', 'partfault', 'wholefault', 'foldretirefault', 'crossfault', 'dirmovefault', 'crosssyncfault', 'crosssyncpendingfault'}
        if writer_fence:
            assert phase == 'crossfault' and signals[:1] == [f'M3:cross-{writer_fence}-writer-fenced'], (
                signals, output[-6000:])
            signals.pop(0)
        if phase in faults:
            assert len(signals) == 2 and 'I/O error, dev vda' in signals[0], (signals, output[-6000:])
            output += '\n' + signals.pop(0) + '\n'
        assert signals == [marker], (signals, output[-6000:])
        if phase in ('fault', 'partial'):
            assert 'I/O error, dev vda' in output, output[-6000:]
        assert 'M3:exit=' not in output, output[-6000:]
    else:
        expected = (['M3:frontier-ready'] if intervene is not None else
                    ['M3:ordinary-native-write-ack'] if phase == 'write' else [])
        if intervene is not None and phase == 'livedamagedread' and shape == 'sparse':
            completed = ['M3:ordinary-native-verified-window-reused',
                         'M3:ordinary-native-damaged-extent-neighbors-unpublished']
            expected += completed
            # Kernel diagnostics can split ttyS0 writes byte-for-byte. Require
            # the exact clean-serial records, then merge them for callers that
            # inspect the complete boot evidence.
            output += ''.join(f'\n{record}\n' for record in completed)
        assert signals == expected, (signals, output[-6000:])
        assert output.splitlines().count(f'M3:ordinary-named-{phase}-verified') == 1, output[-6000:]
        assert output.splitlines().count('M3:exit=0') == 1, output[-6000:]
    assert not any(x in output for x in ('WARNING:', 'Kernel panic', 'BUG:', 'Oops:', 'rcu: stall')), output[-6000:]
    return output


def u64(image, at):
    return struct.unpack_from('<Q', image, at)[0]


def fixture_targets(image, shape, count=None):
    # The fixture has a unique inode count for each shape. Use its last
    # signed root and selected manifest to target actual dependency bytes.
    # This is intentionally not an alternate admission reader.
    num_inodes = count if count is not None else {'inline': 3, 'indexed': 163, 'sparse': 4, 'symlink': 6}[shape]
    candidates = []
    at = image.find(b'VLOSREC1')
    while at >= 0:
        body = at + 96
        if image[at + 12:at + 16] == b'\x60\0\0\0' and body + FILESYSTEM_AUTHENTICATED_ROOT_BYTES <= len(image):
            candidates.append((at, body))
        at = image.find(b'VLOSREC1', at + 8)
    roots = [(at, body) for at, body in candidates
             if image[body:body + 12] == b'VFSROOT1\x06\0\0\0'
             and u64(image, at + 24) == FILESYSTEM_AUTHENTICATED_ROOT_BYTES
             and image[body + 76:body + 84] == b'VFSRATH1'
             and u64(image, body + 44) == num_inodes]
    _, root = max(roots, key=lambda row: u64(image, row[0] + 16))
    def current_dep(magic, checksum, key=None):
        matching = [(at, body) for at, body in candidates
                    if image[body:body + 8] == magic and u64(image, at + 32) == checksum
                    and (key is None or image[at + 56:at + 88] == key)]
        return max(matching, key=lambda row: u64(image, row[0] + 16))

    _, superblock = current_dep(b'VLFSHEAD', u64(image, root + 52))
    manifest_at, manifest = current_dep(b'VLFSPLAN', u64(image, root + 60))
    end = manifest + u64(image, manifest_at + 24)
    rows = range(manifest + 36, end, 44)
    if shape in ('symlink', 'symlink-create'):
        spelling = {None: b'../target', 4: b'./ordinary', 20: b'\xff' + b'z' * 4094}[count]
        targets = []
        for row in rows:
            if image[row:row+2] != b'\x05\0':
                continue
            frame, payload = current_dep(b'VFSCHNK1', u64(image, row + 36), image[row + 4:row + 36])
            end = payload + u64(image, frame + 24)
            if image[payload + 44:end] == spelling:
                targets.append(payload + 44)
        target, = targets
        # Like the other damage fixtures, target only the signed manifest's
        # object. The mounted reader, not this locator, verifies its receipt.
        yield 'symlink-target', target if shape == 'symlink' else target - 44
    elif shape == 'indexed':
        directory_pages = [current_dep(b'VFSDPAGE', u64(image, row + 36), image[row + 4:row + 36])[1]
                           for row in rows if image[row:row + 2] == b'\x08\x00']
        # Force tests to cover a real branch, not merely an indexed leaf.
        assert len(directory_pages) >= 3
        yield 'directory-branch', next(body for body in directory_pages if image[body + 24] > 1)
        yield 'directory-leaf', next(body for body in directory_pages if image[body + 24] == 1)
    elif shape == 'sparse':
        # Two separated nonzero writes must leave absent grains, rather than
        # allocating and storing a dense all-zero middle. Select the last
        # actual chunk from the signed manifest for the negative boot.
        layouts = [current_dep(b'VFSCMAN2', u64(image, row + 36), image[row + 4:row + 36])[1]
                   for row in rows if image[row:row + 2] == b'\x04\x00']
        sparse = next(body for body in layouts if u64(image, body + 28) == 3 * 131072 + 21)
        assert u64(image, sparse + 44) == 2
        assert [u64(image, sparse + 52 + i * 40) for i in range(2)] == [0, 3]
        for entry, index in enumerate((0, 3)):
            checksum = u64(image, sparse + 52 + entry * 40 + 24)
            row = next(i for i in rows if image[i:i + 2] == b'\x05\x00' and u64(image, i + 36) == checksum)
            at, payload = current_dep(b'VFSCHNK1', checksum, image[row + 4:row + 36])
            assert u64(image, payload + 28) == index
            if entry == 0:
                assert u64(image, at + 24) > 32768
            yield ('first-data-chunk' if entry == 0 else 'last-data-chunk'), payload
    else:
        yield 'superblock', superblock
        yield 'manifest', manifest
        for tag, role, magic in [('inode', 2, b'VFSINOD1'), ('directory', 3, b'VFSDIRS1'),
                                 ('content-layout', 4, b'VFSCMAN2'), ('content-chunk', 5, b'VFSCHNK1')]:
            row = next(i for i in rows if image[i:i + 2] == bytes((role, 0)))
            _, payload = current_dep(magic, u64(image, row + 36), image[row + 4:row + 36])
            yield tag, payload


def staged(after, start, entry_id, offset, expected):
    def raw(at, size):
        assert after[at:at + 8] == b'VLOSREC1'
        assert u64(after, at + 24) == size
        return at + 96 + size + 16 + 112
    entry = raw(start, len(expected))
    assert after[start + 96:start + 96 + len(expected)] == expected
    assert after[entry + 96:entry + 104] == b'VFSILOG1'
    assert u64(after, entry + 108) == entry_id
    assert u64(after, entry + 157) == offset
    assert u64(after, entry + 165) == len(expected)
    assert u64(after, entry + 16) == u64(after, start + 16) + 1
    return raw(entry, 101)


def fault_arms(disk):
    slots = (282624, 286720, 290816)
    before = disk.read_bytes()

    def choices(data):
        return [data[at:at + RAW_CHOICE_BYTES] for at in slots]

    def checked_triple(data, start, row, offset, expected):
        head = staged(data, start, row, offset, expected)
        assert data[head:head + 8] == b'VLOSREC1'
        assert u64(data, head + 24) == 8 and u64(data, head + 96) == row + 1
        assert u64(data, head + 16) == u64(data, start + 16) + 2
        return head, head + 224 + 8

    def outside_choices(data):
        return data[:slots[0]] + b''.join(
            data[start + RAW_CHOICE_BYTES:end] for start, end in zip(slots, slots[1:])
        ) + data[slots[2] + RAW_CHOICE_BYTES:stop]

    original = choices(before)
    assert original == [original[0]] * 3 and not any(original[0][48:184])
    stop = 294912
    while before[stop:stop + 8] == b'VLOSREC1':
        stop += 224 + u64(before, stop + 24)
    start = stop
    assert before[start:start + 96] == bytes(96)
    for phase, flushes in (('prefix', 0), ('head', 1), ('partial', 3)):
        arm = work / f'fault-{phase}.raw'
        sp.run(['cp', '--sparse=always', disk, arm], check=True)
        # One flush prepares the complete triple and its witness. The
        # next settles the normals. A witness alone does not select data.
        rules = evidence / f'fault-{phase}.conf'
        states = ''.join(f'[set-state]\nevent = "flush_to_disk"\nstate = "{i}"\n'
                         f'new_state = "{i + 1}"\n\n' for i in range(1, flushes + 1))
        rules.write_text(states + '[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                         + f'state = "{flushes + 1}"\n')
        boot(arm, 'inline', 'partial' if phase == 'partial' else 'fault',
             f'fault-{phase}', fault=f'blkdebug:{rules}:{arm}')
        after = arm.read_bytes()
        selected = choices(after)
        if phase == 'prefix':
            assert before == after, 'prefix rejection changed the member'
        else:
            assert outside_choices(after) == outside_choices(before)
            head, end = checked_triple(after, start, 0, 9, b'fresh')
            count = int(phase == 'partial')
            a, b, witness = selected
            assert a == b and a[8:48] == witness[8:48] == original[0][8:48]
            assert u64(a, 0) == u64(original[0], 0) + count
            assert u64(witness, 0) == u64(a, 0) + 1
            if count:
                assert struct.unpack_from('<QQ', a, 136) == (end, u64(after, head + 16))
                head, end = checked_triple(after, end, 1, 11, b'ZY')
                assert a[48:136] == witness[48:136] and a[152:184] != witness[152:184]
            else:
                assert a == original[0]
            assert struct.unpack_from('<QQ', witness, 136) == (end, u64(after, head + 16))
            assert after[end:end + 96] == bytes(96) and before[end + 96:] == after[end + 96:]
            (evidence / f'fault-{phase}-prefix.txt').write_text(
                f'first-data={start} witness-head={head} witness-end={end} selected-rows={count}\n')
            boot(arm, 'inline', 'subset' if count else 'pendingold', f'fault-{phase}-native')
            assert arm.read_bytes() == after
            resumed = work / f'resume-{phase}.raw'
            sp.run(['cp', '--sparse=always', arm, resumed], check=True)
            label, offset, value = ('one', 11, b'UV') if count else ('zero', 9, b'other')
            boot(resumed, 'inline', f'resume{label}')
            written = resumed.read_bytes()
            assert outside_choices(written) == outside_choices(after)
            pos, sequence = (struct.unpack_from('<QQ', a, 136) if count else
                             (end, u64(after, head + 16)))
            assert written[start:pos] == after[start:pos]
            settled = choices(written)
            assert settled == [settled[0]] * 3 and settled[0] != witness
            if count:
                # Writable reentry folds the acknowledged first row from its
                # selected end. It replaces, rather than folds, the staged row.
                assert u64(settled[0], 0) == u64(a, 0) + 3
                birth = u64(settled[0], 8)
                assert birth > u64(a, 8)
                chunk_seen = False
                while sequence < birth:
                    assert written[pos:pos + 8] == b'VLOSREC1'
                    sequence += 1
                    assert u64(written, pos + 16) == sequence
                    size = u64(written, pos + 24)
                    body = written[pos + 96:pos + 96 + size]
                    if body.startswith(b'VFSCHNK1'):
                        assert body[44:] == b'ordinary fresh filesystem\n'
                        chunk_seen = True
                    pos += 224 + size
                assert chunk_seen and body.startswith(b'TFSPRC3\0')
            else:
                assert settled[0][8:48] == a[8:48]
                assert u64(settled[0], 0) == u64(witness, 0)
            # Cleanup retires the prior head, entry and data keys. In the
            # partial case these cover the folded first row; the unselected
            # suffix is excluded by the newly authenticated prefix window.
            first_entry = start + 224 + u64(after, start + 24)
            first_head = first_entry + 224 + u64(after, first_entry + 24)
            for i, record in enumerate((first_head, first_entry, start), 1):
                assert written[pos:pos + 8] == b'VLOSREC1'
                assert written[pos + 10:pos + 12] == b'\x02\x00' and u64(written, pos + 24) == 0
                assert u64(written, pos + 16) == sequence + i
                assert written[pos + 56:pos + 88] == after[record + 56:record + 88]
                pos += 224
            head, new_end = checked_triple(written, pos, 0, offset, value)
            assert struct.unpack_from('<QQ', settled[0], 136) == (new_end, u64(written, head + 16))
            assert written[new_end:new_end + 96] == bytes(96)
            assert written[new_end + 96:] == after[new_end + 96:]
            (evidence / f'resume-{phase}-head.txt').write_text(
                f'previous-head={count} appended-data={pos} head-record={head} new-head=1\n')
            boot(resumed, 'inline', f'check{label}')
            resumed.unlink()
        if phase == 'partial':
            witnessed_overwrite_repair(arm, after, start, struct.unpack_from('<Q', a, 136)[0], slots)
        (evidence / f'fault-{phase}-member.sha256').write_text(
            f'{hashlib.sha256(before).hexdigest()} before\n'
            f'{hashlib.sha256(after).hexdigest()} after\n')
        boot(arm, 'inline', 'first' if phase == 'partial' else 'reopen', f'fault-{phase}-reopen')


def witnessed_overwrite_repair(arm, pending, first, stop, slots):
    def clone(source, label, damage=None):
        raw = work / f'{label}.raw'
        sp.run(['cp', '--sparse=always', source, raw], check=True)
        if damage is not None:
            with raw.open('r+b', buffering=0) as f:
                value, = os.pread(f.fileno(), 1, damage)
                assert os.pwrite(f.fileno(), bytes([value ^ 0x80]), damage) == 1
                os.fdatasync(f.fileno())
        return raw

    def digest(raw):
        with raw.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    def check_readers(raw, label, native, expected):
        before = digest(raw)
        boot(raw, 'inline', native, f'{label}-native')
        assert digest(raw) == before
        output = boot(raw, 'inline', 'fuseview', f'{label}-fuse')
        assert f'M3:readonly-fuse-bytes={expected}' in output.splitlines(), output[-6000:]
        assert digest(raw) == before

    data_len = u64(pending, stop + 24)
    for tag, at in (('data-header', stop), ('data-footer', stop + 96 + data_len),
                    ('entry-header', stop + 224 + data_len)):
        raw = clone(arm, f'witnessed-{tag}', at)
        check_readers(raw, f'{tag}-predecessor', 'subset', 'first-fresh')
        # FUSE already admits the old view for writing. Do not let its fold
        # repair the image on which the native writer is tested.
        fuse = clone(raw, f'witnessed-{tag}-fuse')
        boot(fuse, 'inline', 'first', f'{tag}-fuse-writable')
        fuse.unlink()
        boot(raw, 'inline', 'resumeone', f'{tag}-resume')
        check_readers(raw, f'{tag}-replacement', 'pendingreplacement', 'replacement')
        raw.unlink()

    for label, sector in (('stop-write', None), ('witness-write', slots[2] // 512)):
        raw = clone(arm, label, stop)
        before = digest(raw)
        rules = evidence / f'{label}.conf'
        rule = '[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
        if sector is not None:
            rule += f'sector = "{sector}"\n'
        rules.write_text(rule)
        fuse = clone(raw, f'{label}-fuse')
        out = boot(fuse, 'inline', 'fuseoverwritefault', f'{label}-fuse-failed',
                   fault=f'blkdebug:{rules}:{fuse}')
        operation = 'sync abandoned filesystem intent stop' if sector is None else 'sync raw intent selector repair'
        assert operation in out, out[-6000:]
        if sector is None:
            assert digest(fuse) == before
        else:
            # Writable FUSE Pool import can publish lifecycle labels before
            # named recovery. Compare the entire region between those
            # labels, including both normals and the unretired witness.
            label_bytes = 256 << 10
            data_end = len(pending) - label_bytes
            with fuse.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                observed, original = memoryview(media), memoryview(pending)
                assert observed[label_bytes:stop] == original[label_bytes:stop]
                assert observed[stop:stop + 96] == bytes(96)
                assert observed[stop + 96:data_end] == original[stop + 96:data_end]
                observed.release()
                original.release()
        boot(fuse, 'inline', 'first', f'{label}-fuse-retry')
        fuse.unlink()
        boot(raw, 'inline', 'overwriterepairfault', label, fault=f'blkdebug:{rules}:{raw}')
        if sector is None:
            assert digest(raw) == before
        else:
            # The stop alone must be stable when retirement fails. In
            # particular the old normals and next witness are byte-identical.
            expected = hashlib.sha256(memoryview(pending)[:stop])
            expected.update(bytes(96))
            expected.update(memoryview(pending)[stop + 96:])
            assert digest(raw) == expected.hexdigest()
            torn = clone(raw, 'stop-torn-witness', slots[2] + RAW_CHOICE_BYTES - 1)
            check_readers(torn, 'torn-witness', 'subset', 'first-fresh')
            torn_before = digest(torn)
            repair_only = clone(torn, 'restore-witness-only')
            boot(repair_only, 'inline', 'repairwitnessonly', 'torn-witness-only-restored')
            at = slots[2]
            # Compare every byte, including the rest of the torn selector's
            # sector. Mount without a new write must only restore the witness.
            with repair_only.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media, \
                    torn.open('rb') as g, mmap.mmap(g.fileno(), 0, access=mmap.ACCESS_READ) as preimage:
                before = memoryview(preimage)
                wanted = hashlib.sha256(before[:at])
                wanted.update(memoryview(pending)[slots[0]:slots[0] + RAW_CHOICE_BYTES])
                wanted.update(before[at + RAW_CHOICE_BYTES:])
                assert hashlib.sha256(media).hexdigest() == wanted.hexdigest()
                before.release()
            check_readers(repair_only, 'torn-witness-only-recovered', 'subset', 'first-fresh')
            repair_only.unlink()
            boot(torn, 'inline', 'repaircustody', 'torn-witness-custody')
            assert digest(torn) == torn_before
            boot(torn, 'inline', 'overwriterepairfault', 'torn-witness-repair-write-failed',
                 fault=f'blkdebug:{rules}:{torn}')
            assert digest(torn) == torn_before
            boot(torn, 'inline', 'resumeone', 'torn-witness-retry')
            check_readers(torn, 'torn-witness-replacement', 'pendingreplacement', 'replacement')
            torn.unlink()

            # Without the successor witness, a torn continuation cannot
            # authorize manufacturing a stop or writing a normal copy.
            no_stop = clone(arm, 'torn-witness-no-stop', stop)
            with no_stop.open('r+b', buffering=0) as f:
                value, = os.pread(f.fileno(), 1, slots[2] + RAW_CHOICE_BYTES - 1)
                assert os.pwrite(f.fileno(), bytes([value ^ 0x80]), slots[2] + RAW_CHOICE_BYTES - 1) == 1
                os.fdatasync(f.fileno())
            before_no_stop = digest(no_stop)
            boot(no_stop, 'inline', 'pendingbad', 'torn-witness-no-stop-refused')
            assert digest(no_stop) == before_no_stop
            no_stop.unlink()

            beyond = clone(arm, 'torn-witness-later-stop', slots[2] + RAW_CHOICE_BYTES - 1)
            check_readers(beyond, 'torn-witness-later-stop', 'subset', 'first-fresh')
            boot(beyond, 'inline', 'repairbad', 'torn-witness-later-stop-writer-refused')
            beyond.unlink()
        check_readers(raw, f'{label}-predecessor', 'subset', 'first-fresh')
        boot(raw, 'inline', 'resumeone', f'{label}-retry')
        check_readers(raw, f'{label}-replacement', 'pendingreplacement', 'replacement')
        raw.unlink()

    damaged = clone(arm, 'damaged-selected-overwrite', first)
    before = digest(damaged)
    boot(damaged, 'inline', 'pendingbad', 'selected-overwrite-refused')
    assert digest(damaged) == before
    damaged.unlink()


def selected_payload_damage(disk):
    arm = work / 'pending-damaged.raw'
    sp.run(['cp', '--sparse=always', disk, arm], check=True)
    with arm.open('r+b') as fh, mmap.mmap(fh.fileno(), 0) as image:
        # Locate the second selected write payload by its exact fixture ID,
        # range and bytes. Check that the ordinary reader rejects this edge.
        pos = image.find(b'VFSILOG1')
        while pos >= 0:
            if (u64(image, pos + 12), u64(image, pos + 61), u64(image, pos + 69)) == (1, 11, 2):
                break
            pos = image.find(b'VFSILOG1', pos + 8)
        assert pos >= 0
        record = pos - 96 - 96 - 2 - 16 - 112
        assert image[record:record + 8] == b'VLOSREC1'
        payload = record + 96
        assert image[payload:payload + 2] == b'ZY'
        image[payload] ^= 0x80
        image.flush()
        os.fsync(fh.fileno())
    output = boot(arm, 'inline', 'pendingbad')
    assert f'ordinary member: payload checksum mismatch at {payload}' in output, output[-6000:]


def create_pages(path, selector):
    # Inspect the test fixture's selected manifest, not an alternate mount
    # reader. Each page must keep exactly the same adjacent receipt frame.
    with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        frames = {}
        manifests = {}
        manifest_checksum = None
        at = 294912
        while media[at:at + 8] == b'VLOSREC1' and u64(media, at + 16) <= u64(selector, 8):
            end = at + 96 + u64(media, at + 24)
            if media[at + 10:at + 12] == b'\x01\0':
                magic = media[at + 96:at + 104]
                if magic == b'VLFSPLAN':
                    manifests[u64(media, at + 32)] = (at + 96, end)
                if magic == b'VFSROOT1':
                    manifest_checksum = u64(media, at + 96 + 60)
                if magic == b'VFSDPAGE':
                    key = media[at + 56:at + 88]
                    receipt = end + 128
                    assert media[receipt:receipt + 8] == b'VLOSREC1'
                    assert u64(media, receipt + 16) == u64(media, at + 16) + 1
                    assert key not in frames
                    frames[key] = (at, u64(media, at + 112), media[at + 120],
                                   media[receipt:receipt + 128 + u64(media, receipt + 24)])
            at = end + 128
        start, end = manifests[manifest_checksum]
        return {key: frames[key] for row in range(start + 36, end, 44)
                if media[row:row + 2] == b'\x08\0'
                for key in [media[row + 4:row + 36]]}


def native_create(seed, kind, fill=0):
    prefix = {'regular': 'create', 'directory': 'mkdir', 'symlink': 'symlink', 'rename': 'moved', 'unlink': 'unlinked', 'replace': 'replace', 'rmdir': 'removed-dir'}[kind]

    label_base = f'{prefix}-fill{fill}' if fill else prefix

    def run(path, phase, label, fault=None):
        return boot(path, 'inline', phase, f'{label_base}-{label}', fault=fault,
                    extra=f'tidefs_create_kind={kind} tidefs_create_fill={fill}')

    slots = (282624, 286720, 290816)

    def selectors(path):
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in slots]

    def inode(log):
        return re.findall(r'^M3:ordinary-created-inode=(\d+)$', log, flags=re.MULTILINE)

    if fill or kind in ('replace', 'rmdir'):
        seeded = work / f'{label_base}-seed.raw'
        sp.run(['cp', '--sparse=always', seed, seeded], check=True)
        run(seeded, 'dirseed', 'seed')
        seed = seeded
    original = selectors(seed)
    assert original == [original[0]] * 3
    generation, birth = struct.unpack_from('<QQ', original[0])
    first = (generation + 1) & 1
    old_pages = create_pages(seed, original[0]) if fill >= 16 and kind not in ('rename', 'unlink', 'replace', 'rmdir') else None
    for label, fail in [('acknowledged', None), ('before-first-normal', first)]:
        path = work / f'{label_base}-{label}.raw'
        sp.run(['cp', '--sparse=always', seed, path], check=True)
        fault = None
        if fail is not None:
            conf = evidence / f'{label_base}-{label}.conf'
            conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                            f'sector = "{slots[fail] // 512}"\n')
            fault = f'blkdebug:{conf}:{path}'
        live = run(path, 'dircreate' if fault is None else 'dirfault', label, fault=fault)
        stage = selectors(path)
        new = stage[2]
        assert u64(new, 0) == generation + 1 and u64(new, 8) > birth
        if old_pages is not None:
            new_pages = create_pages(path, new)
            retained = old_pages.keys() & new_pages.keys()
            assert all(old_pages[key] == new_pages[key] for key in retained)
            if fill == 16:
                assert [v[2] for v in old_pages.values()] == [1]
                assert [v[2] for v in new_pages.values()] == [1, 1, 2]
                assert not retained
            else:
                assert len(new_pages) == len(old_pages)
                assert max(v[2] for v in new_pages.values()) == (2 if fill == 20 else 3)
                assert len(new_pages) == (3 if fill == 20 else 7)
                assert len(new_pages) - len(retained) == max(v[2] for v in new_pages.values())
            (evidence / f'{label_base}-{label}-pages.txt').write_text(
                f'old={len(old_pages)} new={len(new_pages)} retained={len(retained)} '
                f'height={max(v[2] for v in new_pages.values())}\n')
        if fault is None:
            assert stage == [new] * 3
            expected = inode(live)
        else:
            assert 'I/O error, dev vda' in live and 'Structure needs cleaning' in live, live[-6000:]
            assert stage[:2] == original[:2]
            old_log = run(path, 'dirold', 'read-old')
            assert selectors(path) == stage
            damaged = work / f'{label_base}-damaged.raw'
            sp.run(['cp', '--sparse=always', path, damaged], check=True)
            with damaged.open('r+b') as f, mmap.mmap(f.fileno(), 0) as media:
                # Damage a name in the staged parent table, not a selector.
                if kind == 'symlink':
                    body = dict(fixture_targets(media, 'symlink-create', 4 + fill))['symlink-target']
                    edge, delta, magic = body + 44, 44, b'VFSCHNK1'
                elif kind in ('unlink', 'replace', 'rmdir'):
                    edge = media.rfind(b'VFSDIRS1') + 28
                    delta, magic = 28, b'VFSDIRS1'
                else:
                    edge = media.rfind(f'{prefix}-new'.encode())
                    delta, magic = (37, b'VFSDPAGE') if fill else (40, b'VFSDIRS1')
                assert edge >= delta and media[edge - delta:edge - delta + 8] == magic
                media[edge] ^= 0x80
                media.flush()
                os.fsync(f.fileno())
            rejected = run(damaged, 'dirinvalid', 'damaged')
            assert f'payload checksum mismatch at {edge - delta}' in rejected
            assert selectors(damaged) == stage
            damaged.unlink()
            # The normals share a writeback batch. A fault on its second
            # block need not persist the first. Construct just that verified
            # receipt-prefix image separately from the real fault above.
            partial = work / f'{label_base}-one-normal.raw'
            sp.run(['cp', '--sparse=always', path, partial], check=True)
            with partial.open('r+b') as f:
                f.seek(slots[first])
                assert f.write(new) == len(new)
                f.flush()
                os.fsync(f.fileno())
            partial_selectors = selectors(partial)
            assert partial_selectors[first] == new
            assert partial_selectors[first ^ 1] == original[first ^ 1]
            partial_inode = inode(run(partial, 'dirrepair', 'repair-one-normal'))
            assert len(partial_inode) == 1 and selectors(partial) == [new] * 3
            assert inode(run(partial, 'dirhandoff', 'handoff-one-normal')) == partial_inode * 2
            assert selectors(partial) == [new] * 3
            partial.unlink()
            expected = inode(run(path, 'dirrepair', f'repair-{label}'))
        assert len(expected) == 1
        if kind in ('rename', 'unlink', 'replace', 'rmdir') and fault is not None:
            assert re.findall(r'^M3:ordinary-old-inode=(\d+)$', old_log, re.MULTILINE) == expected
        assert selectors(path) == [new] * 3
        assert inode(run(path, 'dirhandoff', f'handoff-{label}')) == expected * 2
        assert selectors(path) == [new] * 3
        path.unlink()

    if fill or kind in ('replace', 'rmdir'):
        seed.unlink()


def native_sync_growth(seed):
    slots = (282624, 286720, 290816)

    def select(path):
        with path.open('rb') as f:
            return [os.pread(f.fileno(), RAW_CHOICE_BYTES, at) for at in slots]

    def stamps(log, event):
        values = re.findall(rf'^M3:grow-times-{event}=(-?\d+\.\d{{9}}:-?\d+\.\d{{9}})$', log, re.M)
        assert values and all(a == b for a, b in (value.split(':') for value in values)), values
        return values

    def run(path, phase, label, fault=None):
        return boot(path, 'inline', phase, f'sync-grow-{label}', fault=fault,
                    extra=f'tidefs_growth_old={old} tidefs_growth_sync=1 tidefs_growth_linked={linked}')

    for old, linked in ((0, 0), (2, 0), (2, 1)):
        case = f'{old}-linked' if linked else str(old)
        image = work / f'sync-grow-{case}.raw'
        sp.run(['cp', '--sparse=always', seed, image], check=True)
        run(image, 'growseed', f'seed-{case}')
        prior = select(image)
        assert prior == [prior[0]] * 3
        generation = u64(prior[0], 0) + 1
        failed = work / f'sync-grow-fault-{case}.raw'
        sp.run(['cp', '--sparse=always', image, failed], check=True)
        live = stamps(run(image, 'growlive', f'live-{case}'), 'ack')
        assert len(live) == 1
        selected = select(image)
        assert selected == [selected[2]] * 3 and u64(selected[2], 0) == generation
        assert stamps(run(image, 'growhandoff', f'handoff-{case}'), 'cold') == live * 2
        assert select(image) == selected
        conf = evidence / f'sync-grow-fault-{case}.conf'
        conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                        f'sector = "{slots[generation & 1] // 512}"\n')
        out = run(failed, 'growfault', f'fault-{case}', fault=f'blkdebug:{conf}:{failed}')
        assert 'I/O error, dev vda' in out and 'Structure needs cleaning' in out
        pending = select(failed)
        assert pending[:2] == prior[:2] and u64(pending[2], 0) == generation
        out = run(failed, 'growold', f'old-{case}')
        assert select(failed) == pending
        stamp = stamps(run(failed, 'growrepair', f'repair-{case}'), 'cold')
        assert len(stamp) == 1 and select(failed) == [pending[2]] * 3
        assert stamps(run(failed, 'growhandoff', f'recovered-{case}'), 'cold') == stamp * 2
        failed.unlink()
        image.unlink()


def native_growth(seed):
    slots = (282624, 286720, 290816)

    def select(path):
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in slots]

    def clone(src, dst):
        sp.run(['cp', '--sparse=always', src, dst], check=True)

    def run(path, phase, label, old=0, fault=None):
        return boot(path, 'inline', phase, 'grow-' + label, fault=fault,
                    extra=f'tidefs_growth_old={old}')

    source = work / 'grow.raw'
    clone(seed, source)
    run(source, 'growseed', 'seed')
    for old in (0, 1):
        prior = select(source)
        assert prior == [prior[0]] * 3
        first = (u64(prior[0], 0) + 1) & 1
        fault_disk = work / f'grow-fault-{old}.raw'
        clone(source, fault_disk)
        run(source, 'growlive', f'live-{old}', old)
        aligned = select(source)
        assert u64(aligned[0], 0) == u64(prior[0], 0) + 1
        assert aligned == [aligned[0]] * 3
        reopened = run(source, 'growhandoff', f'handoff-{old}', old)
        assert f'M3:checked-growfuse-{old}' in reopened
        assert select(source) == aligned
        conf = evidence / f'grow-fault-{old}.conf'
        conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                        f'sector = "{slots[first] // 512}"\n')
        out = run(fault_disk, 'growfault', f'fault-{old}', old, fault=f'blkdebug:{conf}:{fault_disk}')
        assert 'I/O error, dev vda' in out
        pending = select(fault_disk)
        new = pending[2]
        assert pending[:2] == prior[:2] and u64(new, 0) == u64(aligned[0], 0)
        run(fault_disk, 'growold', f'old-{old}', old)
        assert select(fault_disk) == pending
        if old:
            bad = work / 'grow-bad.raw'
            clone(fault_disk, bad)
            with bad.open('r+b') as f, mmap.mmap(f.fileno(), 0) as media:
                prefix = b'tidefs-growth-base\ntidefs-growth-second\n'
                data = media.rfind(prefix)
                assert data >= 44 and media[data-44:data-36] == b'VFSCHNK1'
                media[data + len(prefix) - 3] ^= 0x80
                media.flush()
                os.fsync(f.fileno())
            out = run(bad, 'growinvalid', 'bad', old)
            assert f'payload checksum mismatch at {data - 44}' in out
            assert select(bad) == pending
            bad.unlink()
            partial = work / 'grow-partial.raw'
            clone(fault_disk, partial)
            with partial.open('r+b') as f:
                f.seek(slots[first])
                assert f.write(new) == len(new)
                f.flush()
                os.fsync(f.fileno())
            # This copy has exactly one normal advanced, independently of
            # which writes the real batched selector fault let reach media.
            assert select(partial)[first] == new and select(partial)[first ^ 1] == prior[first ^ 1]
            run(partial, 'growrepair', 'repair-one-normal', old)
            assert select(partial) == [new] * 3
            out = run(partial, 'growhandoff', 'handoff-one-normal', old)
            assert f'M3:checked-growfuse-{old}' in out
            assert select(partial) == [new] * 3
            partial.unlink()
        run(fault_disk, 'growrepair', f'repair-{old}', old)
        assert select(fault_disk) == [new] * 3
        out = run(fault_disk, 'growhandoff', f'recovered-{old}', old)
        assert f'M3:checked-growfuse-{old}' in out
        assert select(fault_disk) == [new] * 3
        fault_disk.unlink()
    source.unlink()

    # The writev accepts one grain from a larger vector, replacing the
    # unaligned EOF grain and adding another.
    # Stay within one append window to test growth independently of rollover.
    source = work / 'grow-chunked.raw'
    clone(seed, source)
    boot(source, 'inline', 'growseed', 'grow-chunked-seed', extra='tidefs_growth_old=2', seconds=900)
    prior = select(source)
    assert prior == [prior[0]] * 3
    first = (u64(prior[0], 0) + 1) & 1
    fault = work / 'grow-chunked-fault.raw'
    clone(source, fault)
    run(source, 'growlive', 'chunked-live', 2)
    successor = select(source)
    assert successor == [successor[0]] * 3 and u64(successor[0], 0) == u64(prior[0], 0) + 1
    run(source, 'growhandoff', 'chunked-live-handoff', 2)
    assert select(source) == successor
    conf = evidence / 'grow-chunked-fault.conf'
    conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                    f'sector = "{slots[first] // 512}"\n')
    out = run(fault, 'growfault', 'chunked-fault', 2, fault=f'blkdebug:{conf}:{fault}')
    assert 'I/O error, dev vda' in out
    pending = select(fault)
    new = pending[2]
    assert pending[:2] == prior[:2] and u64(new, 0) == u64(successor[2], 0)
    run(fault, 'growold', 'chunked-old', 2)
    assert select(fault) == pending
    run(fault, 'growrepair', 'chunked-repair', 2)
    assert select(fault) == [new] * 3
    run(fault, 'growhandoff', 'chunked-repaired-handoff', 2)
    assert select(fault) == [new] * 3
    fault.unlink()
    source.unlink()

    # The predecessor stops just short of the end of the first raw window.
    # The next append must retain its receipts across the selector move.
    spans = (274432, 278528)

    def span_copies(path):
        with path.open('rb') as f:
            return [os.pread(f.fileno(), 88, at) for at in spans]

    source = work / 'grow-window.raw'
    clone(seed, source)
    boot(source, 'inline', 'growseed', 'grow-window-seed', extra='tidefs_growth_old=3', seconds=900)
    before = span_copies(source)
    assert before[0] == before[1]
    old_root = select(source)
    live = work / 'grow-window-live.raw'
    clone(source, live)
    run(live, 'growlive', 'window-live', 3)
    after = span_copies(live)
    assert after[0] == after[1] and after[0][:8] == b'TFRAWSEL'
    assert u64(after[0], 8) == 2 and select(live) != old_root
    out = run(live, 'growhandoff', 'window-live-handoff', 3)
    assert 'M3:checked-growfuse-3' in out
    live.unlink()
    for i, at in enumerate(spans):
        fault = work / f'grow-window-fault-{i}.raw'
        clone(source, fault)
        conf = evidence / f'grow-window-fault-{i}.conf'
        conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                        f'sector = "{at // 512}"\n')
        out = run(fault, 'growfault', f'window-fault-{i}', 3, fault=f'blkdebug:{conf}:{fault}')
        assert 'I/O error, dev vda' in out
        cut = span_copies(fault)
        assert cut[1] == before[1] and select(fault) == old_root
        if i == 0:
            assert cut[0] == before[0]
        else:
            assert cut[0][:8] == b'TFRAWSEL' and u64(cut[0], 8) == 2
        out = run(fault, 'growspanfuse', f'window-fault-{i}-fuse', 3)
        assert 'M3:checked-growspanfuse-3' in out
        fault.unlink()
    source.unlink()


def native_retained_frontier(seed):
    synced = work / 'dirsync.raw'
    shutil.copyfile(seed, synced)
    boot(synced, 'inline', 'dirsync')
    boot(synced, 'inline', 'frontiercold', 'dirsync-native-fuse')
    synced.unlink()
    # Normal receipt selector and raw span selector are separate gates.
    # Neither a cold retry nor another publication may follow a mismatch.
    for tag, offset in [('receipt', 282624), ('span', 274432)]:
        image = work / f'frontier-{tag}.raw'
        sp.run(['cp', '--sparse=always', seed, image], check=True)
        with image.open('r+b', buffering=0) as media, mmap.mmap(media.fileno(), 0) as raw:
            snapshot = None
            saved = None

            def damage():
                nonlocal snapshot, saved
                snapshot = hashlib.sha256(raw).digest()
                saved = raw[offset]
                raw[offset] ^= 0x80
                raw.flush()
                os.fsync(media.fileno())

            boot(image, 'inline', 'frontier', f'frontier-{tag}-fence', intervene=damage)
            assert saved is not None and raw[offset] == saved ^ 0x80
            raw[offset] = saved
            raw.flush()
            os.fsync(media.fileno())
            assert hashlib.sha256(raw).digest() == snapshot
        boot(image, 'inline', 'frontiercold', f'frontier-{tag}-native-fuse')
        image.unlink()


def fail_first_fold_normal(config, start_generation, appends):
    # Each acknowledged overwrite needs two lower flushes; this fold burns
    # a fresh placement reservation, then flushes its frames and witness.
    # Actual configured cut is checked against all three durable selectors.
    flushes = 2 * appends + 2
    first_normal = (start_generation + appends + 1) & 1
    states = ''.join(f'[set-state]\nevent = "flush_to_disk"\nstate = "{i}"\n'
                     f'new_state = "{i + 1}"\n\n' for i in range(1, flushes + 1))
    config.write_text(states + '[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                      f'state = "{flushes + 1}"\nsector = "{(282624, 286720)[first_normal] // 512}"\n')


def assert_prepared_intent_fold(prior, staged, appends):
    a, b, witness = staged
    assert a == b and a[8:48] == prior[8:48]
    assert u64(a, 0) == u64(prior, 0) + appends
    assert any(a[48:184]) and witness[48:184] == a[48:184]
    assert u64(witness, 0) == u64(a, 0) + 1 and u64(witness, 8) > u64(a, 8)
    return witness


def assert_settled_checkpoint(prior, selected, advances, folded=None):
    a, b, witness = selected
    assert a == b == witness and a[48:184] == bytes(136)
    assert u64(a, 0) == u64(prior, 0) + advances and u64(a, 8) > u64(prior, 8)
    if folded is not None:
        assert a[8:48] == folded[8:48] and u64(a, 0) == u64(folded, 0) + 1
    return a


def native_metadata_sync(seed, full_sync=False):
    slots = (282624, 286720, 290816)

    def selected(path):
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in slots]

    def stamps(log, event):
        prefix = f'M3:mtime-ctime-{event}='
        values = [line.removeprefix(prefix) for line in log.splitlines() if line.startswith(prefix)]
        assert all(re.fullmatch(r'-?[0-9]+\.[0-9]{9}:-?[0-9]+\.[0-9]{9}', v) for v in values), values
        return values

    original = selected(seed)
    assert original == [original[0]] * 3 and original[0][48:184] == bytes(136)
    generation, birth = struct.unpack_from('<QQ', original[0])
    conf = evidence / 'native-metadata-sync-fault.conf'
    fail_first_fold_normal(conf, generation, 2)
    for armed in (False, True):
        phase = ('fullsync' if full_sync else 'metasync') + ('fault' if armed else '')
        image = work / f'{phase}.raw'
        sp.run(['cp', '--sparse=always', seed, image], check=True)
        fault = f'blkdebug:{conf}:{image}' if armed else None
        live = boot(image, 'inline', phase, fault=fault)
        before, expected = stamps(live, 'before'), stamps(live, 'expected')
        assert len(before) == 1
        if not (armed and full_sync):
            assert len(expected) == 1 and before != expected
        else:
            assert expected == []
        folded = None
        if armed:
            assert 'I/O error, dev vda' in live and 'Structure needs cleaning' in live
            staged = selected(image)
            folded = assert_prepared_intent_fold(original[0], staged, 2)
            cold = boot(image, 'inline', 'metacold', 'metasync-acknowledged-overwrites')
            # Native read-only retains the committed inode timestamps before
            # the selected checkpoint, but must return both overwrite bytes.
            assert stamps(cold, 'observed') == before and selected(image) == staged
            repaired = boot(image, 'inline', 'metarepair')
            observed = stamps(repaired, 'observed')
            if full_sync:
                assert len(observed) == 1 and observed != before
                assert len(set(observed[0].split(':'))) == 1
                expected = observed
            else:
                assert observed == expected
        settled = assert_settled_checkpoint(original[0], selected(image), 4, folded)
        cold = boot(image, 'inline', 'metahandoff', f'{phase}-native-fuse')
        assert stamps(cold, 'observed') == expected * 2
        assert selected(image) == [settled] * 3
        (evidence / f'{phase}-selectors.txt').write_text(
            f'old={generation}/{birth} overwrites={generation + 1},{generation + 2} '
            f'fold={generation + 3}/{u64(settled, 8)} clear={u64(settled, 0)}/{u64(settled, 8)} repaired={armed}\n')
        image.unlink()


def assert_fold_continued(prior, selected, appends, folded):
    a, b, witness = selected
    assert a == b == witness and a[48:184] != bytes(136)
    # Fold selects the new root, clears the covered prefix, then selects the
    # first overwrite under that root. None of those transitions may vanish.
    assert u64(a, 0) == u64(prior, 0) + appends + 3 and u64(a, 8) > u64(prior, 8)
    if folded is not None:
        assert a[8:48] == folded[8:48]
    return a


def native_live_fold(seed):
    slots = (282624, 286720, 290816)
    def selected(path):
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in slots]
    original = selected(seed)
    assert original == [original[0]] * 3
    generation, birth = struct.unpack_from('<QQ', original[0])
    conf = evidence / 'native-live-fold-fault.conf'
    fail_first_fold_normal(conf, generation, 32)
    for armed in (True, False):
        image = work / ('live-fold-fault.raw' if armed else 'live-fold-clean.raw')
        sp.run(['cp', '--sparse=always', seed, image], check=True)
        suffix = 'prepared' if armed else 'clean'
        if armed:
            # The guest checks EUCLEAN in the captured CLI stderr before
            # signaling; boot separately checks the lower I/O error on ttyS1.
            boot(image, 'inline', 'livefault', fault=f'blkdebug:{conf}:{image}')
            staged = selected(image)
            folded = assert_prepared_intent_fold(original[0], staged, 32)
            boot(image, 'inline', 'pending', 'livefold-fault-pending')
            assert selected(image) == staged
            boot(image, 'inline', 'partnext', 'livefold-prepared-continue')
        else:
            folded = None
            boot(image, 'inline', 'live')
        final = assert_fold_continued(original[0], selected(image), 32, folded)
        boot(image, 'inline', 'partcheck', f'livefold-{suffix}-reopen')
        (evidence / f'native-live-fold-{suffix}.txt').write_text(
            f'old-birth={birth} new-birth={u64(final, 8)} repaired-witness={armed}\n')
        image.unlink()


def native_partial_fold(full):
    slots = (282624, 286720, 290816)
    def selected(path):
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in slots]
    original = selected(full)
    assert original == [original[0]] * 3
    generation, birth = struct.unpack_from('<QQ', original[0])
    config = evidence / 'native-partial-fold-fault.conf'
    fail_first_fold_normal(config, generation, 0)
    for armed in (True, False):
        image = work / ('partial-fold-fault.raw' if armed else 'partial-fold-clean.raw')
        sp.run(['cp', '--sparse=always', full, image], check=True)
        suffix = 'prepared' if armed else 'clean'
        if armed:
            # init checks the exact CLI errors before its cut marker; boot
            # requires the independent lower-I/O record on the signal port.
            boot(image, 'inline', 'partfault', fault=f'blkdebug:{config}:{image}')
            staged = selected(image)
            folded = assert_prepared_intent_fold(original[0], staged, 0)
            assert staged[:2] == original[:2]
            boot(image, 'inline', 'pending', 'partfold-fault-pending')
            assert selected(image) == staged
        else:
            folded = None
        boot(image, 'inline', 'partnext', f'partfold-{suffix}-continue')
        final = assert_fold_continued(original[0], selected(image), 0, folded)
        boot(image, 'inline', 'partcheck', f'partfold-{suffix}-reopen')
        (evidence / f'native-partial-fold-{suffix}.txt').write_text(
            f'old-birth={birth} new-birth={u64(final, 8)} repaired-witness={armed}\n')
        image.unlink()


def native_whole_fold(disk):
    arm = work / 'whole-fold.raw'
    broken = work / 'whole-fold-fault.raw'
    sp.run(['cp', '--sparse=always', disk, arm], check=True)
    offsets = (282624, 286720, 290816)
    def selected(path):
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in offsets]
    original = selected(arm)
    boot(arm, 'inline', 'whole')
    pending = selected(arm)
    a, b, witness = pending
    assert a == b == witness and a[8:48] == original[0][8:48]
    generation, birth = struct.unpack_from('<QQ', original[0])
    assert u64(a, 0) == generation + 2 and a[48:184] != bytes(136)
    # The second write selects its own complete data/entry/head triple.
    with arm.open('rb') as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as media:
        end, head_sequence = struct.unpack_from('<QQ', a, 136)
        at = 294912
        rows = {}
        while at < end and media[at:at + 8] == b'VLOSREC1':
            size = u64(media, at + 24)
            rows[u64(media, at + 16)] = (at, media[at + 96:at + 96 + size])
            at += 224 + size
        assert at == end
        assert rows[head_sequence - 3][1] == struct.pack('<Q', 1)
        head, value = rows[head_sequence]
        assert value == struct.pack('<Q', 2)
        assert rows[head_sequence - 2][1] == b'Ordinary native committed\n'
    boot(arm, 'inline', 'wholepending', 'whole-acknowledged-overwrites')
    assert selected(arm) == pending
    sp.run(['cp', '--sparse=always', arm, broken], check=True)
    config = evidence / 'native-whole-fold-fault.conf'
    fail_first_fold_normal(config, generation + 2, 0)
    output = boot(broken, 'inline', 'wholefault', fault=f'blkdebug:{config}:{broken}')
    assert 'I/O error, dev vda' in output
    incomplete = selected(broken)
    folded = assert_prepared_intent_fold(original[0], incomplete, 2)
    assert incomplete[:2] == pending[:2]
    boot(broken, 'inline', 'wholepending')
    with broken.open('r+b') as f, mmap.mmap(f.fileno(), 0) as media:
        witness_birth = u64(incomplete[2], 8)
        at = 294912
        while media[at:at + 8] == b'VLOSREC1' and u64(media, at + 16) != witness_birth - 15:
            at += 224 + u64(media, at + 24)
        assert media[at + 96:at + 104] == b'VFSCHNK1'
        changed = at + 96 + 44
        byte = media[changed]
        try:
            media[changed] = byte ^ 0x80
            media.flush()
            os.fdatasync(f.fileno())
            out = boot(broken, 'inline', 'repairbad', 'repair-damaged-chunk')
            assert f'payload checksum mismatch at {at + 96}' in out
        finally:
            media[changed] = byte
            media.flush()
            os.fdatasync(f.fileno())
        try:
            media[offsets[2]:offsets[2] + RAW_CHOICE_BYTES] = pending[2]
            media.flush()
            os.fdatasync(f.fileno())
            out = boot(broken, 'inline', 'repairbad', 'repair-missing-witness')
            assert 'unwitnessed newer Pool root' in out
        finally:
            media[offsets[2]:offsets[2] + RAW_CHOICE_BYTES] = incomplete[2]
            media.flush()
            os.fdatasync(f.fileno())
    # Construct the exact stopped state by persisting only the encoded
    # witness in the first normal slot of a real prepared image. This
    # isolates the selector boundary; it is not a physical power cut.
    first = u64(folded, 0) & 1
    mate = first ^ 1
    ordered = work / 'whole-repair-first-normal.raw'
    wrong = work / 'whole-repair-mate-first.raw'
    def put_selector(path, slot, encoded):
        with path.open('r+b') as f:
            f.seek(offsets[slot])
            f.write(encoded)
            f.flush()
            os.fdatasync(f.fileno())
    for path, slot in [(ordered, first), (wrong, mate)]:
        sp.run(['cp', '--sparse=always', broken, path], check=True)
        put_selector(path, slot, incomplete[2])
    def outside_selectors(path):
        digest = hashlib.sha256()
        with path.open('rb') as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as media:
            pos = 0
            for at in offsets:
                digest.update(media[pos:at])
                pos = at + RAW_CHOICE_BYTES
            digest.update(media[pos:])
        return digest.digest()

    untouched = outside_selectors(broken)
    boot(wrong, 'inline', 'repairbad', 'repair-mate-first-refused')
    assert selected(wrong)[first] == incomplete[first]
    assert outside_selectors(wrong) == untouched
    wrong.unlink()
    for evidence_name in ['repair-first-normal', 'repair-already-settled']:
        boot(ordered, 'inline', 'repairseal', evidence_name)
        sealed = assert_settled_checkpoint(original[0], selected(ordered), 4, folded)
        assert outside_selectors(ordered) == untouched
    ordered.unlink()
    assert selected(broken) == incomplete
    boot(broken, 'inline', 'repairseal', 'repair-witness-only')
    assert selected(broken) == [sealed] * 3 and outside_selectors(broken) == untouched
    boot(broken, 'inline', 'repairwrite')
    written = selected(broken)
    assert written[0] == written[1] == written[2] and written[0][8:48] == sealed[8:48]
    assert u64(written[0], 0) == u64(sealed, 0) + 1 and any(written[0][48:184])
    boot(broken, 'inline', 'repaircheck')
    (evidence / 'native-prepared-repair.txt').write_text(
        f'repaired-generation={u64(folded, 0)} repaired-birth={witness_birth} '
        f'verified-and-tested-dependency={at}\n')
    broken.unlink()
    boot(arm, 'inline', 'wholefold')
    committed = assert_settled_checkpoint(original[0], selected(arm), 4)
    (evidence / 'native-whole-fold.txt').write_text(
        f'old-birth={birth} new-birth={u64(committed, 8)} acknowledged-head={head}\n')
    boot(arm, 'inline', 'wholeselected')
    arm.unlink()


def native_block_publication(disk):
    arm = work / 'block-published.raw'
    sp.run(['cp', '--sparse=always', disk, arm], check=True)
    slots = (282624, 286720, 290816)
    with disk.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        generation, birth = struct.unpack_from('<QQ', media, slots[0])
    boot(arm, 'inline', 'blockwrite')
    with arm.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        observed = media[slots[0]:slots[0] + RAW_CHOICE_BYTES]
        final_generation, final_birth = struct.unpack_from('<QQ', observed)
        assert all(media[o:o + RAW_CHOICE_BYTES] == observed for o in slots)
        assert final_generation == generation + 2 and final_birth > birth
    boot(arm, 'inline', 'blockchecked')
    arm.unlink()


def prepared_pool_root(disk):
    arm = work / 'prepared-pool-root.raw'
    sp.run(['cp', '--sparse=always', disk, arm], check=True)
    offsets = (282624, 286720, 290816)
    with disk.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        old = media[offsets[0]:offsets[0] + RAW_CHOICE_BYTES]
        assert all(media[o:o + RAW_CHOICE_BYTES] == old for o in offsets)
        generation, birth = struct.unpack_from('<QQ', old)
        assert generation and birth
    config = evidence / 'pool-root-prepare.conf'
    # Block writes first burn placement generations, then seal the staged
    # root and witness. Pass writes in those two stages; fail normal writes.
    config.write_text(''.join(f'[set-state]\nevent = "flush_to_disk"\nstate = "{i}"\n'
                              f'new_state = "{i + 1}"\n\n' for i in (1, 2))
                      + '[inject-error]\nevent = "write_aio"\nerrno = "5"\nstate = "3"\n')
    out = boot(arm, 'inline', 'publishfault', fault=f'blkdebug:{config}:{arm}')
    assert 'I/O error, dev vda' in out
    with arm.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        assert all(media[o:o + RAW_CHOICE_BYTES] == old for o in offsets[:2])
        witness = media[offsets[2]:offsets[2] + RAW_CHOICE_BYTES]
        new_generation, new_birth = struct.unpack_from('<QQ', witness)
        assert new_generation == generation + 1 and new_birth > birth
        receipts = {}
        at = 294912
        root_key = None
        previous = None
        while media[at:at + 8] == b'VLOSREC1':
            end = at + 96 + u64(media, at + 24) + 16 + 112
            sequence = u64(media, at + 16)
            if sequence in (birth, new_birth):
                assert media[at + 96:at + 104] == b'TFSPRC3\0'
                key = media[at + 104:at + 136]
                assert root_key in (None, key)
                root_key = key
                receipts[sequence] = previous
            previous, at = at, end
        assert set(receipts) == {birth, new_birth}
        p, q = receipts[birth], receipts[new_birth]
        for at in (p, q):
            assert media[at + 56:at + 88] == root_key
            assert media[at + 96:at + 104] == b'TFSPOOL1'
        assert p < q and media[p + 96:p + 128] != media[q + 96:q + 128]
    (evidence / 'pool-root-prepare.txt').write_text(
        f'old-generation={generation} old-birth={birth} old-root={p} '
        f'witness-generation={new_generation} new-birth={new_birth} staged-root={q}\n')
    boot(arm, 'inline', 'prepareold')
    # A bad staged payload does not replace the exact old selected pair.
    # Conversely a bad selected root must refuse, not use staged bytes.
    with arm.open('r+b') as fh, mmap.mmap(fh.fileno(), 0) as image:
        for at, phase, name in ((q, 'prepareold', 'prepare-unselected-damaged'),
                                (p, 'preparebad', 'prepare-selected-damaged')):
            index = at + 96 + 9
            prior = image[index]
            try:
                image[index] ^= 0x80
                image.flush()
                os.fsync(fh.fileno())
                out = boot(arm, 'inline', phase, name)
                if phase == 'preparebad':
                    assert f'payload checksum mismatch at {at + 96}' in out
            finally:
                image[index] = prior
                image.flush()
                os.fsync(fh.fileno())
    # A failed witness write can leave all choices on the authenticated
    # predecessor. Read its exact pair, but do not grant writable custody.
    with arm.open('r+b', buffering=0) as f:
        f.seek(offsets[2])
        assert f.write(old) == len(old)
        os.fdatasync(f.fileno())
    boot(arm, 'inline', 'prepareold', 'prepare-no-successor-witness')
    with arm.open('r+b', buffering=0) as f:
        # A missing rail copy cannot authorize this unprepared read.
        f.seek(offsets[2])
        assert f.write(bytes(len(old))) == len(old)
        os.fdatasync(f.fileno())
        out = boot(arm, 'inline', 'preparebad', 'prepare-missing-old-witness')
        assert f'unwitnessed newer Pool root at {q + 96}' in out
        # Put the exact old choice back and damage its paired root instead.
        f.seek(offsets[2])
        assert f.write(old) == len(old)
        f.seek(p + 96 + 9)
        byte = f.read(1)
        f.seek(p + 96 + 9)
        assert f.write(bytes((byte[0] ^ 0x80,))) == 1
        os.fdatasync(f.fileno())
        out = boot(arm, 'inline', 'preparebad', 'prepare-unwitnessed-damaged-old')
        assert f'payload checksum mismatch at {p + 96}' in out
    arm.unlink()


def selected_before_retirement(disk, read_only=False, donors=()):
    arm = work / 'selected-before-retirement.raw'
    sp.run(['cp', '--sparse=always', disk, arm], check=True)
    slots = (282624, 286720, 290816)
    label = 256 << 10
    def read_state(path):
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            selector = media[slots[0]:slots[0] + RAW_CHOICE_BYTES]
            assert all(media[o:o + RAW_CHOICE_BYTES] == selector for o in slots)
            head, root, stop, frames = None, None, 294912, {}
            while media[stop:stop + 8] == b'VLOSREC1':
                length = u64(media, stop + 24)
                is_put = media[stop + 10:stop + 12] == b'\x01\0'
                frames[u64(media, stop + 16)] = stop
                if is_put and length == 8 and u64(media, stop + 96) == 32:
                    head = stop
                stop += 224 + length
            birth = u64(selector, 8)
            receipt = frames[birth]
            assert media[receipt + 96:receipt + 104] == b'TFSPRC3\0'
            root = frames[birth - 1]
            assert media[root + 96:root + 104] == b'TFSPOOL1'
            key = media[head + 56:head + 88]
            labels = media[:label], media[-label:]
            return selector, head, key, root, stop, labels
    old, head, key, root, _, clean_labels = read_state(arm)
    boot(arm, 'inline', 'foldcutclear' if read_only else 'foldcut', extra=f'tidefs_head_key={key.hex()}')
    new, head_after, key_after, new_root, stop, labels = read_state(arm)
    assert u64(new, 0) > u64(old, 0) and u64(new, 8) > u64(old, 8)
    assert (head, key) == (head_after, key_after) and new_root > root
    if read_only:
        assert u64(new, 0) == u64(old, 0) + 1
        assert old[48:184] == new[48:184] and any(new[48:184])
        assert u64(new, 136) == head + 232
        assert u64(new, 144) == u64(old, 144) and any(new[152:184])
    with arm.open('r+b', buffering=0) as f:
        f.seek(stop)
        assert f.read(96) == bytes(96)
        # If the userspace owner left an active label, restore only the
        # fixture's exported identity. Never change root/receipt/log bytes.
        if labels != clean_labels:
            f.seek(0)
            assert f.write(clean_labels[0]) == label
            f.seek(-label, os.SEEK_END)
            assert f.write(clean_labels[1]) == label
            os.fdatasync(f.fileno())
    (evidence / 'fold-selected-before-retire.txt').write_text(
        f'old-birth={u64(old, 8)} selected-birth={u64(new, 8)} '
        f'old-root={root} selected-root={new_root} active-head={head} '
        f'append-stop={stop} restored-export-labels={labels != clean_labels}\n')
    boot(arm, 'inline', 'foldchecked')
    if read_only:
        def digest():
            with arm.open('rb') as member:
                return hashlib.file_digest(member, 'sha256').hexdigest()

        before = digest()
        states = []
        for attempt in (1, 2):
            out = boot(arm, 'inline', 'fuseview', f'fold-selected-fuse-read-only-{attempt}')
            state, = re.findall(r'^M3:readonly-fuse-bytes=([a-z]+)$', out, re.MULTILINE)
            states.append(state)
            assert digest() == before, f'selected FUSE observation {attempt} wrote the member'
        boot(arm, 'inline', 'foldchecked', 'fold-selected-native-read-only-again')
        assert digest() == before
        (evidence / 'fold-selected-read-only-view.txt').write_text(
            f'covered-active-head=32 selected-member={before} native=acknowledged fuse={states}\n')
        if states != ['acknowledged'] * 2:
            raise SystemExit(f'M3 covered read-only FUSE: expected acknowledged, observed {states}')
        for variant, slot, donor in donors:
            # Both alternate frames were emitted and acknowledged by a real
            # writer on the same member. The exact head and selector survive.
            # Slot 3 is completely overwritten: the final projection alone
            # cannot distinguish it, even on the already folded clone.
            at = head - (31 - slot) * (225 + 325 + 232) - (225 + 325)
            with donor.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                end = staged(media, at, slot, 0, b'X')
                assert end == at + 225 + 325
                alternate = media[at:end]
            with disk.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                assert staged(media, at, slot, 0, b'O') == end
                for relative in (0, 225):
                    start = at + relative
                    assert media[start + 16:start + 32] == alternate[relative + 16:relative + 32]
                    assert media[start + 56:start + 88] == alternate[relative + 56:relative + 88]
            for state, good in (('covered', arm), ('pending', disk)):
                bad = work / f'{state}-selected-{variant}.raw'
                sp.run(['cp', '--sparse=always', good, bad], check=True)
                with bad.open('r+b') as member:
                    member.seek(at)
                    assert member.write(alternate) == len(alternate)
                    member.flush()
                    os.fsync(member.fileno())
                assert read_state(bad) == read_state(good)
                with bad.open('rb') as member:
                    changed = hashlib.file_digest(member, 'sha256').hexdigest()
                stem = f'{state}-valid-{variant}'
                boot(bad, 'inline', 'foldcoveredbad', stem + '-native')
                out = boot(bad, 'inline', 'fuseprefixbad', stem + '-fuse')
                assert 'selected intent prefix identity differs' in out
                with bad.open('rb') as member:
                    assert hashlib.file_digest(member, 'sha256').hexdigest() == changed
                with (evidence / 'fold-selected-read-only-view.txt').open('a') as log:
                    log.write(f'{stem}={changed} native=refused fuse=refused selectors-and-head=unchanged\n')
                bad.unlink()
        arm.unlink()
        return
    def append_frames(media, start):
        while media[start:start + 8] == b'VLOSREC1':
            yield start
            start += 224 + u64(media, start + 24)

    def map_tracking(media, frames, base):
        maps = [at + 96 for at in frames
                if media[at + 96:at + 104] == b'VFSEMAP1' and u64(media, at + 104) == 3]
        (at,) = maps
        count = struct.unpack_from('<I', media, at + 38)[0]
        ids = [u64(media, at + 42 + i * 28) for i in range(count)]
        assert media[at - 40:at - 8] != bytes(32) and u64(media, at - 80) >= base
        return u64(media, at + 30), ids, at

    assert new[48:184] == bytes(136)
    with arm.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        folded_birth = u64(new, 8)
        origin = [at for at in append_frames(media, head + 232) if u64(media, at + 16) < folded_birth]
        prior_id, old_ids, _ = map_tracking(media, origin, u64(old, 8) + 1)
        assert len(old_ids) > 1 and prior_id > max(old_ids)
        last_seq = u64(media, head + 16)
        triple_frames = [at for at in append_frames(media, 294912)
                         if last_seq - 95 <= u64(media, at + 16) <= last_seq]
        assert len(triple_frames) == 96
        assert triple_frames[-1] == head
        old_keys = [key]
        for data, entry, old_head in zip(triple_frames[::3], triple_frames[1::3], triple_frames[2::3]):
            assert staged(media, data, u64(media, old_head + 96) - 1,
                          u64(media, entry + 157), media[data + 96:data + 96 + u64(media, data + 24)]) == old_head
            assert media[old_head + 56:old_head + 88] == key
            old_keys.extend(media[at + 56:at + 88] for at in (data, entry))
        assert len(old_keys) == 65 and len(set(old_keys)) == 65

    broken = work / 'after-head-before-reuse.raw'
    sp.run(['cp', '--sparse=always', arm, broken], check=True)
    config = evidence / 'fold-head-retired.conf'
    config.write_text('[set-state]\nevent = "flush_to_disk"\nstate = "1"\nnew_state = "2"\n'
                      '[inject-error]\nevent = "write_aio"\nerrno = "5"\nstate = "2"\n')
    output = boot(broken, 'inline', 'foldretirefault', fault=f'blkdebug:{config}:{broken}')
    assert 'I/O error, dev vda' in output
    with broken.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        assert all(media[o:o + RAW_CHOICE_BYTES] == new for o in slots)
        assert media[stop:stop + 12] == b'VLOSREC1\3\0\2\0'
        assert media[stop + 56:stop + 88] == key and u64(media, stop + 24) == 0
        assert media[stop + 224:stop + 320] == bytes(96)
    boot(broken, 'inline', 'foldchecked', 'fold-retire-fault-reopen')
    broken.unlink()

    full = work / 'fold-retire-fullsync.raw'
    sp.run(['cp', '--sparse=always', arm, full], check=True)
    boot(full, 'inline', 'foldretirefull')
    with full.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        choice = media[slots[0]:slots[0] + RAW_CHOICE_BYTES]
        assert all(media[o:o + RAW_CHOICE_BYTES] == choice for o in slots)
        assert u64(choice, 0) == u64(new, 0) + 3 and u64(choice, 8) > folded_birth
        assert choice[48:184] == bytes(136)
        fresh_next, ids, compacted = map_tracking(media, append_frames(media, stop), folded_birth + 1)
        assert ids == [prior_id] and fresh_next == prior_id + 1
        assert u64(media, compacted + 50) == 0 and u64(media, compacted + 58) == 26
    boot(full, 'inline', 'foldretirenew', 'fold-retire-fullsync-native-fuse')
    full.unlink()

    boot(arm, 'inline', 'foldretire')
    with arm.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        choice = media[slots[0]:slots[0] + RAW_CHOICE_BYTES]
        assert all(media[o:o + RAW_CHOICE_BYTES] == choice for o in slots)
        assert u64(choice, 0) == u64(new, 0) + 1 and choice[8:48] == new[8:48]
        deleted = set()
        for i in range(65):
            at = stop + i * 224
            assert media[at:at + 12] == b'VLOSREC1\3\0\2\0'
            deleted.add(media[at + 56:at + 88])
        assert deleted == set(old_keys) and media[stop + 56:stop + 88] == key
        reused = stop + 65 * 224
        head_new = staged(media, reused, 0, 18, b'!')
        assert media[head_new + 56:head_new + 88] == key
        assert u64(media, head_new + 24) == 8 and u64(media, head_new + 96) == 1
        assert u64(choice, 136) == head_new + 232 and u64(choice, 144) == u64(media, head_new + 16)
        assert any(choice[48:136]) and any(choice[152:184])
        (evidence / 'fold-slot-reuse.txt').write_text(
            f'old-head-tombstone={stop} reused-payload={reused} new-head={head_new} new-head-value=1\n'
            f'full-sync-map: replaced-ids={old_ids} selected-id={prior_id} next-id={fresh_next}\n')
    boot(arm, 'inline', 'foldretirenew')
    arm.unlink()


def native_cross_rename(fill, replace, link=None):
    unlink = link in ('unlinksame', 'unlinkcross')
    retained = link in ('replacealiasone', 'replacealiastwo')
    source_move = link in ('movealiasone', 'movealiastwo')
    slots = (282624, 286720, 290816)
    tag = f'link-{link}-fill{fill}' if link else f'cross{"-replace" if replace else ""}-fill{fill}'
    seed = work / f'{tag}-seed.raw'

    def run(image, phase, label, fault=None):
        log = boot(image, 'inline', phase, f'{tag}-{label}', fault,
                   writer_fence=('victim' if replace else 'source' if source_move else None)
                   if phase == 'crossfault' else None,
                   extra=f'tidefs_create_fill={fill} tidefs_cross_replace={int(replace)}'
                         + (f' tidefs_link={link}' if link else ''))
        return (re.findall(r'^M3:cross-inode=(\d+)$', log, flags=re.MULTILINE),
                re.findall(r'^M3:cross-victim=(\d+)$', log, flags=re.MULTILINE),
                log.splitlines().count('M3:cross-victim-pin-verified'))

    def selectors(image):
        with image.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in slots]

    def digest(image):
        with image.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').digest()

    with seed.open('xb') as f:
        f.truncate(96 << 20)
    run(seed, 'crossseed', 'seed')
    identity, victim, pinned = run(seed, 'crossold', 'before')
    assert len(victim) == int(replace) and victim != identity and pinned == 0
    old = selectors(seed)
    gen, birth = struct.unpack_from('<QQ', old[0])
    assert old == [old[0]] * 3 and len(identity) == 1
    for armed in (False, True):
        label = 'prepared' if armed else 'acknowledged'
        arm = work / f'{tag}-{label}.raw'
        sp.run(['cp', '--sparse=always', seed, arm], check=True)
        fault = None
        if armed:
            cfg = evidence / f'{tag}-selector-fault.conf'
            cfg.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                           f'sector = "{slots[(gen + 1) & 1] // 512}"\n')
            fault = f'blkdebug:{cfg}:{arm}'
        observed, live_victim, pinned = run(arm, 'crossfault' if armed else 'crosslive', label, fault)
        assert live_victim == victim and pinned == int(replace and not armed and not retained)
        stage = selectors(arm)
        witness = stage[2]
        assert u64(witness, 0) == gen + 1 and u64(witness, 8) > birth
        if armed:
            assert stage[:2] == old[:2] and not observed
            before = digest(arm)
            assert run(arm, 'crossold', 'prepared-old') == (identity, victim, 0)
            assert selectors(arm) == stage and digest(arm) == before
            broken = work / f'{tag}-damaged.raw'
            sp.run(['cp', '--sparse=always', arm, broken], check=True)
            with broken.open('r+b') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_WRITE) as image:
                if unlink or retained:
                    # Locate the candidate inode by authenticated payload
                    # identity, not by an append-count assumption. Receipts
                    # and retained directory pages can change its sequence.
                    cursor, candidates = 294912, []
                    while image[cursor:cursor + 8] == b'VLOSREC1':
                        length = u64(image, cursor + 24)
                        payload = cursor + 96
                        if (u64(image, cursor + 16) > birth
                                and u64(image, cursor + 16) <= u64(witness, 8)
                                and image[payload:payload + 8] == b'VFSINOD1'
                                and u64(image, payload + 12) == int((victim if retained else identity)[0])
                                and image[payload + 44:payload + 48] == (1).to_bytes(4, 'little')):
                            candidates.append(payload + 44)
                        cursor += 224 + length
                    assert len(candidates) == 1, candidates
                    where = candidates[0]
                else:
                    where = image.rfind(b'destination')
                    assert where > 294912 and image[where - 4:where] == (11).to_bytes(4, 'little')
                image[where] ^= 0x80
                image.flush()
                os.fsync(f.fileno())
            before = digest(broken)
            run(broken, 'crossrefuse', 'prepared-damaged')
            assert selectors(broken) == stage and digest(broken) == before
            broken.unlink()
            assert run(arm, 'crossrepair', 'prepared-sealed') == (identity, victim if retained else [], 0)
        else:
            assert observed == identity
        assert selectors(arm) == [witness] * 3
        if source_move:
            before = digest(arm)
        assert run(arm, 'crossnew', f'{label}-native') == (identity, victim if retained else [], 0)
        assert run(arm, 'crossfuse', f'{label}-fuse') == (identity, victim if retained else [], 0)
        if source_move:
            assert digest(arm) == before
        arm.unlink()
    if unlink:
        writer = work / f'{tag}-writer.raw'
        sp.run(['cp', '--sparse=always', seed, writer], check=True)
        assert run(writer, 'crosswrite', 'writer-sync-cut') == (identity, [], 0)
        assert run(writer, 'crosswritenew', 'writer-cold-native') == (identity, [], 0)
        assert run(writer, 'crosswritefuse', 'writer-cold-fuse') == (identity, [], 0)
        writer.unlink()
        pending = work / f'{tag}-pending.raw'
        sp.run(['cp', '--sparse=always', seed, pending], check=True)
        assert run(pending, 'crosspending', 'pending-other-edits-refusal') == ([], [], 0)
        pending.unlink()
        linked_checkpoint(seed, fill, link, tag, old, identity)
    seed.unlink()


def linked_checkpoint(seed, fill, link, tag, old, identity):
    slots = (282624, 286720, 290816)
    extra = f'tidefs_create_fill={fill} tidefs_link={link}'
    generation = u64(old[0], 0)

    def run(disk, phase, label, fault=None):
        return boot(disk, 'inline', phase, f'{tag}-checkpoint-{label}', fault, extra)

    def observed(log, count):
        rows = re.findall(rf'^M3:linked-checkpoint ino=(\d+) nlink={count} times=([0-9.]+:[0-9.]+)$',
                          log, flags=re.MULTILINE)
        assert len(rows) == 1, log[-3000:]
        return rows[0]

    def digest(disk):
        with disk.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').digest()

    def selected(disk):
        with disk.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            return [media[o:o + RAW_CHOICE_BYTES] for o in slots]

    for phase in ('crosssync', 'crosssyncfault', 'crosssyncunlink', 'crosssyncpending', 'crosssyncpendingfault'):
        disk = work / f'{tag}-{phase}.raw'
        sp.run(['cp', '--sparse=always', seed, disk], check=True)
        gone = phase in ('crosssyncunlink', 'crosssyncpending', 'crosssyncpendingfault')
        label = phase.removeprefix('crosssync') or 'sync'
        if phase.endswith('fault'):
            cfg = evidence / f'{tag}-checkpoint-{label}-cut.conf'
            fail_first_fold_normal(cfg, generation, 1)
            fault = run(disk, phase, label, f'blkdebug:{cfg}:{disk}')
            assert 'I/O error, dev vda' in fault
            stage = selected(disk)
            folded = assert_prepared_intent_fold(old[0], stage, 1)
            before = digest(disk)
            assert observed(run(disk, 'crosssynccold', label + '-old'), 2)[0] == identity[0]
            assert digest(disk) == before
            damaged = work / f'{tag}-checkpoint-damaged.raw'
            sp.run(['cp', '--sparse=always', disk, damaged], check=True)
            with damaged.open('r+b') as f, mmap.mmap(f.fileno(), 0) as image:
                # The prepared whole chunk differs from both the old chunk and
                # the acknowledged one-byte intent. Damage just that dependency.
                needle = b'Cross parent durable bytes\n'
                at = image.find(needle, u64(stage[0], 136))
                assert at >= u64(stage[0], 136) + 96 + 44 and image.find(needle, at + 1) < 0
                assert image[at-44:at-36] == b'VFSCHNK1'
                image[at] ^= 0x80
                image.flush()
                os.fdatasync(f.fileno())
            damaged_hash = digest(damaged)
            run(damaged, 'crosssyncdamage', label + '-damaged')
            assert digest(damaged) == damaged_hash
            damaged.unlink()
            live = run(disk, 'crosssyncpendingrepair' if gone else 'crosssyncrepair', label + '-repair')
            assert_settled_checkpoint(old[0], selected(disk), 3, folded)
        else:
            live = run(disk, phase, phase)
            assert_settled_checkpoint(old[0], selected(disk), 3 + (phase == 'crosssyncunlink'))
        before = digest(disk)
        count = 1 if gone else 2
        cold = run(disk, 'crosssyncgone' if gone else 'crosssynccold', phase + '-cold')
        assert observed(live, count) == observed(cold, count)
        assert observed(cold, count)[0] == identity[0] and digest(disk) == before
        user = run(disk, 'crosssyncfusegone' if gone else 'crosssyncfuse', phase + '-fuse')
        assert observed(user, count)[1] == observed(cold, count)[1]
        if phase == 'crosssyncpending':
            target = f'M3:linked-reused ino={identity[0]}'
            assert target in run(disk, 'crosssyncreuse', 'reuse')
            assert target in run(disk, 'crosssyncread', 'reuse-cold')
        disk.unlink()


def read_only_fuse_prefix():
    def digest(path):
        with path.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    def read_only(disk, phase, label):
        before = digest(disk)
        output = boot(disk, 'inline', phase, label)
        assert digest(disk) == before, f'{label} changed the member'
        return output

    def outcome(output):
        states = [line.split('=', 1)[1] for line in output.splitlines()
                  if line.startswith('M3:readonly-fuse-bytes=')]
        observed, = states
        return observed

    disk = work / 'same-member.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    before = disk.read_bytes()
    assert outcome(read_only(disk, 'fuseview', 'clean-fuse-read-only')) == 'predecessor'
    slots = (282624, 286720, 290816)
    if not read_only_refusal_only:
        # Use the exact bytes emitted by one acknowledged writer. Preserve
        # all frames and choose real selector copies from either side of
        # the transition, rather than inventing a checksum or a mock head.
        single = work / 'same-member-first-overwrite.raw'
        sp.run(['cp', '--sparse=always', disk, single], check=True)
        boot(single, 'inline', 'resumezero', 'acknowledge-first-overwrite')
        previous = before[slots[0]:slots[0] + RAW_CHOICE_BYTES]
        with single.open('rb') as f:
            successor, mate, witness = [os.pread(f.fileno(), RAW_CHOICE_BYTES, at) for at in slots]
        assert successor == mate == witness
        assert u64(successor, 0) == u64(previous, 0) + 1 and successor[8:48] == previous[8:48]
        first_normal = u64(successor, 0) & 1
        for label, selected_slots, expect in (
            ('unselected-frames', (), 'predecessor'),
            ('witness-only', (2,), 'predecessor'),
            ('one-normal-and-witness', (first_normal, 2), 'first-overwrite'),
            ('settled-overwrite', (0, 1, 2), 'first-overwrite'),
        ):
            arm = work / f'{label}.raw'
            sp.run(['cp', '--sparse=always', single, arm], check=True)
            with arm.open('r+b') as member:
                for i, at in enumerate(slots):
                    member.seek(at)
                    member.write(successor if i in selected_slots else previous)
                member.flush()
                os.fsync(member.fileno())
            read_only(arm, 'pendingold' if expect == 'predecessor' else 'pendingselected', f'{label}-native')
            assert outcome(read_only(arm, 'fuseview', f'{label}-fuse')) == expect
            arm.unlink()
        single.unlink()
    boot(disk, 'inline', 'cut')
    after = disk.read_bytes()
    old, chosen = (image[slots[0]:slots[0] + RAW_CHOICE_BYTES] for image in (before, after))
    for slot in slots:
        assert before[slot:slot + RAW_CHOICE_BYTES] == old
        assert after[slot:slot + RAW_CHOICE_BYTES] == chosen
    assert chosen[8:48] == old[8:48] and old[48:184] == bytes(136)
    assert u64(chosen, 0) == u64(old, 0) + 32
    assert any(chosen[64:96])  # keyed committed-root identity of the intent base
    assert after[274432:274432 + 88] == before[274432:274432 + 88]
    for i, stop in enumerate((*slots, 294912)):
        begin = 0 if i == 0 else slots[i - 1] + RAW_CHOICE_BYTES
        assert before[begin:stop] == after[begin:stop]
    start = next(i for i in range(294912, len(before)) if before[i] != after[i])
    cursor = start
    writes = [(9, b'fresh'), (11, b'ZY'), (15, b'FS')]
    writes += [(0, b'O' if i & 1 else b'o') for i in range(3, 32)]
    for entry, (offset, payload) in enumerate(writes):
        data_at = cursor
        entry_at = data_at + 224 + len(payload)
        head_at = staged(after, cursor, entry, offset, payload)
        assert after[head_at:head_at + 8] == b'VLOSREC1' and u64(after, head_at + 24) == 8
        assert u64(after, head_at + 96) == entry + 1
        cursor = head_at + 232
    assert u64(chosen, 136) == cursor
    assert u64(chosen, 144) == u64(after, head_at + 16)
    assert any(chosen[152:184]) and chosen[152:184] != after[cursor - 64:cursor - 32]
    assert before[294912:start] == after[294912:start]
    assert before[cursor:] == after[cursor:] and after[cursor:cursor + 96] == bytes(96)
    assert digest(disk) == hashlib.sha256(after).hexdigest()
    read_only(disk, 'pending', 'cut-native-read-only')
    seen = [outcome(read_only(disk, 'fuseview', f'cut-fuse-read-only-{i}')) for i in (1, 2)]
    assert seen[0] == seen[1]
    read_only(disk, 'pending', 'cut-native-read-only-again')
    if not read_only_refusal_only:
        for name, pos in (
            ('data-header', data_at), ('data-body', data_at + 96),
            ('data-footer', entry_at - 128), ('entry-body', entry_at + 96),
            ('head-body', head_at + 96),
            ('erased-data-header', data_at),
        ):
            damaged = work / f'same-member-selected-{name}.raw'
            sp.run(['cp', '--sparse=always', disk, damaged], check=True)
            with damaged.open('r+b') as member:
                member.seek(pos)
                original = member.read(1)
                member.seek(pos)
                member.write(bytes(96) if name.startswith('erased-') else bytes([original[0] ^ 0x80]))
                member.flush()
                os.fsync(member.fileno())
            read_only(damaged, 'pendingbad', f'selected-{name}-native-denied')
            read_only(damaged, 'fuseprefixbad', f'selected-{name}-fuse-denied')
            damaged.unlink()
    assert digest(disk) == hashlib.sha256(after).hexdigest()
    boot(disk, 'inline', 'replay', 'cut-fuse-writable-fold')
    assert digest(disk) != hashlib.sha256(after).hexdigest()
    assert outcome(read_only(disk, 'fuseview', 'folded-fuse-read-only')) == 'acknowledged'
    read_only(disk, 'folded', 'folded-native-read-only')
    (evidence / 'readonly-range-view.txt').write_text(
        f'acknowledged-head=32 unchanged-pool-receipt=3 first-data={start} stop={cursor}\n'
        f'native-read-only=acknowledged fuse-read-only={seen[0]} fuse-writable=acknowledged\n'
        f'before={hashlib.sha256(before).hexdigest()} pending={hashlib.sha256(after).hexdigest()} '
        f'folded={digest(disk)}\n')

    expected = 'refused' if read_only_refusal_only else 'acknowledged'
    if seen != [expected] * 2:
        raise SystemExit(f'M3 read-only FUSE: expected {expected}, observed {seen[0]} for the acknowledged prefix')


if reuse_empty_only:
    disk = work / 'inventory-reuse.raw'
    with disk.open('xb') as f:
        f.truncate(64 << 20)
    boot(disk, 'inline', 'seed')
    label_len = 256 << 10
    back = disk.stat().st_size - label_len
    with disk.open('rb') as f:
        prior = os.pread(f.fileno(), 96, 294912)
        labels = tuple(os.pread(f.fileno(), label_len, at) for at in (0, back))
    assert labels[0][:4096] == labels[1][:4096] and labels[0][297] == 1
    boot(disk, 'inline', 'reuseempty', seconds=180)
    image = disk.read_bytes()
    slots = [274432, 278528]
    assert image[slots[0]:slots[0] + 88] == image[slots[1]:slots[1] + 88]
    desc = u64(image, slots[0] + 16)
    start = u64(image, desc + 16)
    epoch = u64(image, desc + 8)
    with disk.open('rb') as member:
        inventory = span_tip(member.fileno(), image[slots[0]:slots[0] + 88])
    assert inventory.kind == 'full' and inventory.offset == desc and inventory.generation == epoch, inventory
    assert prior[:8] == b'VLOSREC1' and u64(prior, 88) < epoch
    stop = image[start:start + 96]
    assert stop != bytes(96) and (stop[:8] != b'VLOSREC1' or u64(stop, 88) != epoch)
    before = hashlib.sha256(image).hexdigest()
    raw_digest = hashlib.sha256(memoryview(image)[label_len:back]).hexdigest()
    dirty_labels = (image[:label_len], image[back:])
    print(f'epoch={epoch} descriptor={desc} start={start} stop-magic={stop[:8]!r} stop-epoch={u64(stop, 88)}', flush=True)
    del image
    boot(disk, 'inline', 'reuseview', 'actual-fuse-selected-inventory')
    with disk.open('rb') as member:
        assert hashlib.file_digest(member, 'sha256').hexdigest() == before
    # The unclean FUSE owner's labels are not native clean-export custody.
    # Supply the fixture's original exported identity without changing any
    # post-cut byte between the two labels, even if a real FUSE export
    # would rotate the inventory and lose this exact test boundary.
    with disk.open('r+b') as member:
        for at, data in zip((0, back), labels):
            assert os.pwrite(member.fileno(), data, at) == len(data)
        os.fdatasync(member.fileno())
    with disk.open('rb') as member, mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_READ) as media:
        middle = memoryview(media)[label_len:back]
        assert hashlib.sha256(middle).hexdigest() == raw_digest
        del middle
        clean_digest = hashlib.sha256(media).hexdigest()
    boot(disk, 'inline', 'reusenative', 'actual-native-selected-inventory')
    with disk.open('rb') as member:
        assert hashlib.file_digest(member, 'sha256').hexdigest() == clean_digest
    (evidence / 'inventory-reuse-cut.txt').write_text(
        f'epoch={epoch} first-header={start} unchanged-raw-region={raw_digest}\n'
        f'cut={before} exported-label-fixture={clean_digest} labels-restored={dirty_labels != labels}\n')
    def read_at(path, at, size):
        with path.open('rb') as member:
            data = os.pread(member.fileno(), size, at)
        assert len(data) == size
        return data

    def image_digest(path):
        with path.open('rb') as member:
            return hashlib.file_digest(member, 'sha256').hexdigest()

    def reuse_selectors(path):
        choice, mate, witness = [read_at(path, at, RAW_CHOICE_BYTES)
                                 for at in (282624, 286720, 290816)]
        assert choice == mate == witness
        return choice

    predecessor = reuse_selectors(disk)
    span = read_at(disk, slots[0], 88)
    assert u64(span, 8) == epoch and predecessor[48:184] == bytes(136)
    for label, header in [('foreign-epoch', prior), ('stale-bytes', bytes([0xA7]) * 96)]:
        arm = work / f'reuse-{label}.raw'
        sp.run(['cp', '--sparse=always', disk, arm], check=True)
        with arm.open('r+b') as member:
            member.seek(start)
            member.write(header)
            member.flush()
            os.fsync(member.fileno())
        with arm.open('rb') as member:
            before = hashlib.file_digest(member, 'sha256').hexdigest()
        boot(arm, 'inline', 'reuseview', f'{label}-fuse-read-only')
        boot(arm, 'inline', 'reusenative', f'{label}-native-read-only')
        with arm.open('rb') as member:
            assert hashlib.file_digest(member, 'sha256').hexdigest() == before
        boot(arm, 'inline', 'resumezero', f'{label}-native-append')
        chosen = reuse_selectors(arm)
        assert u64(chosen, 0) == u64(predecessor, 0) + 1 and chosen[8:48] == predecessor[8:48]
        assert read_at(arm, slots[0], 88) == read_at(arm, slots[1], 88) == span
        assert u64(chosen, 96) == epoch and chosen[104:136] == span[24:56]
        end = u64(chosen, 136)
        assert start < end <= u64(read_at(arm, desc, 32), 24)
        frames = read_at(arm, start, end - start)
        head = staged(frames, 0, 0, 9, b'other')
        assert head + 232 == len(frames) and frames[head:head + 8] == b'VLOSREC1'
        assert u64(frames, head + 96) == 1 and u64(chosen, 144) == u64(frames, head + 16)
        assert any(chosen[152:184]) and read_at(arm, end, 96) == bytes(96)
        pending = image_digest(arm)
        extra = 'tidefs_reuse=1'
        boot(arm, 'inline', 'pendingselected', f'{label}-native-acknowledged', extra=extra)
        result = boot(arm, 'inline', 'fuseview', f'{label}-fuse-acknowledged', extra=extra)
        assert 'M3:readonly-fuse-bytes=first-overwrite' in result and image_digest(arm) == pending
        boot(arm, 'inline', 'reusefold', f'{label}-native-fold')
        folded = reuse_selectors(arm)
        assert folded[8:48] != predecessor[8:48] and folded[48:184] == bytes(136)
        after = image_digest(arm)
        assert after != pending
        boot(arm, 'inline', 'pendingselected', f'{label}-native-folded', extra=extra)
        result = boot(arm, 'inline', 'fuseview', f'{label}-fuse-folded', extra=extra)
        assert 'M3:readonly-fuse-bytes=first-overwrite' in result and image_digest(arm) == after
        (evidence / f'{label}-reuse.txt').write_text(
            f'epoch={epoch} first-data={start} end={end} receipt={u64(chosen, 8)}\n'
            f'before={before} pending={pending} folded={after}\n')
        arm.unlink()
    raise SystemExit(0)


def native_ingest_reclaim_refusal():
    if shutil.which('b3sum') is None:
        raise SystemExit('--ingest-reclaim-refusal-only requires b3sum')
    format_offset = 270336
    span_offsets = (274432, 278528)
    disk = work / 'ingest-reclaim.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    growth = 'tidefs_growth_old=3'
    boot(disk, 'inline', 'seed', 'reclaim-seed')
    boot(disk, 'inline', 'growseed', 'reclaim-before-rollover', extra=growth, seconds=900)
    with disk.open('rb') as f:
        prior, mate = [os.pread(f.fileno(), 88, at) for at in span_offsets]
    assert prior == mate and prior.startswith(b'TFRAWSEL')
    boot(disk, 'inline', 'growlive', 'reclaim-rollover', extra=growth)
    boot(disk, 'inline', 'reclaimcontrol', 'reclaim-unmarked-import')

    def digest(path):
        with path.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    def seal(body):
        out = sp.check_output(['b3sum'], input=identity + body)
        return body + bytes.fromhex(out.split()[0].decode())

    before = digest(disk)
    with disk.open('rb') as f:
        header = os.pread(f.fileno(), 80, format_offset)
        assert header.startswith(b'TFSBLK2\0')
        identity = header[16:48]
        left, right = [os.pread(f.fileno(), 88, at) for at in span_offsets]
        assert left == right == seal(left[:56])
        assert u64(left, 8) == u64(prior, 8) + 1 and prior == seal(prior[:56])
        at = u64(left, 16)
        descriptor = os.pread(f.fileno(), 144, at)
        inventory = span_tip(f.fileno(), left)
    assert descriptor.startswith(b'TFRAWDES') and descriptor == seal(descriptor[:112])
    assert inventory.kind == 'full' and descriptor[32:72] == prior[16:56], inventory
    assert left[24:56] == descriptor[112:]
    marked = seal(b'TFRAWRCM' + descriptor[8:112])
    selected = seal(left[:24] + marked[112:])
    # Keep the exported label, receipt and checkpoint inventory unchanged.
    # These are persisted selector states, not hardware power cuts.
    for label, copies in (
        ('mixed-left', (selected, prior)), ('mixed-right', (prior, selected)),
        ('survivor', (selected, bytes(88))), ('settled', (selected, selected)),
    ):
        with disk.open('r+b') as f:
            assert os.pwrite(f.fileno(), marked, at) == len(marked)
            for offset, copy in zip(span_offsets, copies):
                assert os.pwrite(f.fileno(), copy, offset) == len(copy)
            os.fsync(f.fileno())
        staged = digest(disk)
        out = boot(disk, 'inline', 'reclaimrefuse', 'reclaim-' + label)
        assert digest(disk) == staged, (label, 'kernel changed the member')
        assert out.count(f'ordinary member: selected ingest reclaim requires guarded startup at {at}') >= 2
    with disk.open('r+b') as f:
        assert os.pwrite(f.fileno(), descriptor, at) == len(descriptor)
        for offset in span_offsets:
            assert os.pwrite(f.fileno(), left, offset) == len(left)
        os.fsync(f.fileno())
    assert digest(disk) == before
    boot(disk, 'inline', 'reclaimcontrol', 'reclaim-restored-import')

    # The Runtime test may provide the same selected typed completion it
    # verified read-only. Expose a private copy to the guest.
    if fixture := os.environ.get('TIDEFS_TEST_TYPED_RECLAIM_IMAGE'):
        typed = work / 'typed-ingest-reclaim.raw'
        with open(fixture, 'rb') as src, typed.open('xb') as dst:
            shutil.copyfileobj(src, dst)
        before = digest(typed)
        out = boot(typed, 'inline', 'reclaimrefuse', 'reclaim-typed-settled')
        assert digest(typed) == before, 'kernel changed the typed completion member'
        assert out.count('ordinary member: selected ingest reclaim requires guarded startup at ') >= 2


if reclaim_refusal_only:
    native_ingest_reclaim_refusal()
    raise SystemExit(0)


if sync_growth_only:
    disk = work / 'sync-growth.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    native_sync_growth(disk)
    raise SystemExit(0)


if full_sync_only:
    disk = work / 'full-sync.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    native_metadata_sync(disk, full_sync=True)
    peer = work / 'full-sync-foreign.raw'
    with peer.open('xb') as f:
        f.truncate(96 << 20)
    boot(peer, 'inline', 'seed', 'full-sync-peer-seed', extra='tidefs_fullsync_peer=1')
    before = peer.read_bytes()
    live = boot(peer, 'inline', 'fullsyncforeign')
    expected = re.findall(r'^M3:mtime-ctime-expected=([^\r\n]+)$', live, re.M)
    assert len(expected) == 1
    after = peer.read_bytes()
    slots = (282624, 286720, 290816)
    old, chosen = (image[slots[0]:slots[0] + RAW_CHOICE_BYTES] for image in (before, after))
    assert all(before[o:o + RAW_CHOICE_BYTES] == old for o in slots)
    assert all(after[o:o + RAW_CHOICE_BYTES] == chosen for o in slots)
    # First peer overwrite, fold and clear; main O_SYNC overwrite, fold
    # and clear; second peer overwrite selects the new lane's slot zero.
    assert u64(chosen, 0) == u64(old, 0) + 7 and u64(chosen, 8) > u64(old, 8)
    assert old[48:184] == bytes(136) and any(chosen[48:184])
    end = u64(chosen, 136)
    start = end - (3 * 224 + 2 + 101 + 8)
    assert start >= 294912 and u64(after, start + 16) > u64(chosen, 8)
    head = staged(after, start, 0, 11, b'ZY')
    assert head + 232 == end and after[head:head + 8] == b'VLOSREC1'
    assert u64(after, head + 24) == 8 and u64(after, head + 96) == 1
    assert u64(chosen, 144) == u64(after, head + 16) == u64(after, start + 16) + 2
    cold = boot(peer, 'inline', 'fullsynccold')
    assert re.findall(r'^M3:mtime-ctime-observed=([^\r\n]+)$', cold, re.M) == expected * 2
    assert hashlib.sha256(after).digest() == hashlib.sha256(peer.read_bytes()).digest()
    raise SystemExit(0)


if read_only_covered_only:
    disk = work / 'same-member-before-retirement.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    donors = []
    for variant, label, slot in ((1, 'last-overwrite', 31), (2, 'overwritten-row', 3)):
        donor = work / f'same-seed-alternate-{label}.raw'
        sp.run(['cp', '--sparse=always', disk, donor], check=True)
        boot(donor, 'inline', 'cut', f'alternate-{label}-cut', extra=f'tidefs_alternate={variant}')
        donors.append((label, slot, donor))
    boot(disk, 'inline', 'cut')
    selected_before_retirement(disk, read_only=True, donors=donors)
    raise SystemExit(0)


def symbolic_link_handoff():
    disk = work / 'same-member-symlink.raw'
    with disk.open('xb') as f:
        f.truncate(128 << 20)
    def inodes(output):
        ids, = re.findall(r'^M3:symlink-inodes=([0-9]+:[0-9]+:[0-9]+)$', output, re.M)
        return ids

    fuse = inodes(boot(disk, 'inline', 'linkseed'))
    with disk.open('r+b', buffering=0) as f, mmap.mmap(f.fileno(), 0) as image:
        before = hashlib.sha256(image).digest()
        native = inodes(boot(disk, 'inline', 'linknative'))
        assert hashlib.sha256(image).digest() == before
        assert inodes(boot(disk, 'inline', 'linkfuse')) == fuse
        assert hashlib.sha256(image).digest() == before
        at = dict(fixture_targets(image, 'symlink'))['symlink-target']
        saved = image[at]
        assert saved == ord('.')
        try:
            image[at] ^= 0x80
            image.flush()
            os.fsync(f.fileno())
            damaged = hashlib.sha256(image).digest()
            for phase in ('linkdamaged', 'linkdamagewrite'):
                boot(disk, 'inline', phase)
                assert hashlib.sha256(image).digest() == damaged, phase
        finally:
            image[at] = saved
            image.flush()
            os.fsync(f.fileno())
        assert inodes(boot(disk, 'inline', 'linknative', 'linkrestored')) == native
        assert hashlib.sha256(image).digest() == before
        # Refuse the first lower write, after the intact dataset is mounted.
        # A pinned O_PATH handle must not read its cached target after fencing.
        rules = evidence / 'symlink-first-write.conf'
        rules.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n')
        boot(disk, 'inline', 'linkfenced', fault=f'blkdebug:{rules}:{disk}')
        assert hashlib.sha256(image).digest() == before
        assert inodes(boot(disk, 'inline', 'linkupdate')) == native
        after = hashlib.sha256(image).digest()
        assert after != before
        assert inodes(boot(disk, 'inline', 'linknativeafter')) == native
        assert hashlib.sha256(image).digest() == after
        assert inodes(boot(disk, 'inline', 'linkfuseafter')) == fuse
        assert hashlib.sha256(image).digest() == after
    disk.unlink()
    print('PASS ordinary native symbolic link handoff, writeback and damaged-target refusal')


def last_symlink_unlink():
    seed = work / 'same-member-before-symlink-unlink.raw'
    with seed.open('xb') as f:
        f.truncate(128 << 20)
    boot(seed, 'inline', 'linkseed')
    slots = (282624, 286720, 290816)

    def selectors(path):
        with path.open('rb') as f:
            return [os.pread(f.fileno(), RAW_CHOICE_BYTES, slot) for slot in slots]

    old = selectors(seed)
    assert old == [old[0]] * 3
    first = (u64(old[0], 0) + 1) & 1
    for label, fail in [('ack', None), ('prepared', slots[first])]:
        path = work / f'symlink-unlink-{label}.raw'
        sp.run(['cp', '--sparse=always', seed, path], check=True)
        if fail is None:
            output = boot(path, 'inline', 'linkunlink')
            assert 'exact detached raw target retained by nofollow handle' in output
        else:
            conf = evidence / 'symlink-unlink-first-normal.conf'
            conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                            f'sector = "{fail // 512}"\n')
            boot(path, 'inline', 'linkunlinkfault', fault=f'blkdebug:{conf}:{path}')
        selected = selectors(path)
        new = selected[2]
        assert u64(new, 0) == u64(old[0], 0) + 1 and u64(new, 8) > u64(old[0], 8)
        if fail is not None:
            assert selected[:2] == old[:2]
            with path.open('r+b') as f, mmap.mmap(f.fileno(), 0) as image:
                before = hashlib.sha256(image).digest()
                boot(path, 'inline', 'linknative', 'unlink-old')
                assert hashlib.sha256(image).digest() == before
            damaged = work / 'symlink-unlink-damaged.raw'
            sp.run(['cp', '--sparse=always', path, damaged], check=True)
            with damaged.open('r+b') as f, mmap.mmap(f.fileno(), 0) as image:
                table = image.rfind(b'VFSDIRS1')
                assert table >= 0 and b'raw-target' not in image[table:table+80]
                image[table + 28] ^= 0x80
                image.flush()
                os.fsync(f.fileno())
                before = hashlib.sha256(image).digest()
                output = boot(damaged, 'inline', 'linkunlinkdamaged')
                assert f'payload checksum mismatch at {table}' in output
                assert hashlib.sha256(image).digest() == before
            damaged.unlink()
            partial = work / 'symlink-unlink-one-normal.raw'
            sp.run(['cp', '--sparse=always', path, partial], check=True)
            with partial.open('r+b') as f:
                assert os.pwrite(f.fileno(), new, slots[first]) == len(new)
                os.fsync(f.fileno())
            assert selectors(partial)[first] == new
            boot(partial, 'inline', 'linkunlinkrepair', 'unlink-repair-one-normal')
            assert selectors(partial) == [new] * 3
            boot(partial, 'inline', 'linkunlinkfuse', 'unlink-handoff-one-normal')
            assert selectors(partial) == [new] * 3
            partial.unlink()
            boot(path, 'inline', 'linkunlinkrepair')
        assert selectors(path) == [new] * 3
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as image:
            after = hashlib.sha256(image).digest()
            for phase in ('linkunlinknative', 'linkunlinkfuse'):
                output = boot(path, 'inline', phase, f'{phase}-{label}')
                assert 'last raw target absent; neighbors unchanged' in output
                assert hashlib.sha256(image).digest() == after
        path.unlink()
    seed.unlink()
    print('PASS ordinary native last-symlink unlink, open handle and cold handback')


def explicit_file_times():
    seed = work / 'same-member-before-explicit-times.raw'
    with seed.open('xb') as f:
        f.truncate(128 << 20)
    boot(seed, 'inline', 'linkseed')
    slots = (282624, 286720, 290816)

    def selectors(path):
        with path.open('rb') as f:
            return [os.pread(f.fileno(), RAW_CHOICE_BYTES, slot) for slot in slots]

    def observed(output, phase):
        fields, = re.findall(rf'^M3:times-{phase}=([^\r\n]+)$', output, re.M)
        return fields.split(':')

    old = selectors(seed)
    assert old == [old[0]] * 3
    first = (u64(old[0], 0) + 1) & 1
    baseline = observed(boot(seed, 'inline', 'timeold', 'times-baseline'), 'timeold')
    for label, fail in [('ack', None), ('prepared', slots[first])]:
        path = work / f'explicit-times-{label}.raw'
        sp.run(['cp', '--sparse=always', seed, path], check=True)
        if fail is None:
            expected = observed(boot(path, 'inline', 'timewrite'), 'timewrite')
        else:
            conf = evidence / 'explicit-times-first-normal.conf'
            conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                            f'sector = "{fail // 512}"\n')
            boot(path, 'inline', 'timefault', fault=f'blkdebug:{conf}:{path}')
        selected = selectors(path)
        new = selected[2]
        assert u64(new, 0) == u64(old[0], 0) + 1 and u64(new, 8) > u64(old[0], 8)
        if fail is not None:
            assert selected[:2] == old[:2]
            with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                before = hashlib.sha256(media).digest()
                assert observed(boot(path, 'inline', 'timeold', 'times-old-on-fault'), 'timeold') == baseline
                assert hashlib.sha256(media).digest() == before
            damaged = work / 'explicit-times-damaged.raw'
            sp.run(['cp', '--sparse=always', path, damaged], check=True)
            with damaged.open('r+b') as f, mmap.mmap(f.fileno(), 0) as media:
                inode = media.rfind(b'VFSINOD1')
                assert inode >= 0 and u64(media, inode+12) == int(baseline[0])
                media[inode+80] ^= 0x80
                media.flush()
                os.fsync(f.fileno())
                before = hashlib.sha256(media).digest()
                output = boot(damaged, 'inline', 'timedamage')
                assert f'payload checksum mismatch at {inode}' in output
                assert hashlib.sha256(media).digest() == before
            damaged.unlink()
            expected = observed(boot(path, 'inline', 'timerepair'), 'timerepair')
        assert expected[:3] == baseline[:3] and expected[-1] == baseline[-1]
        assert selectors(path) == [new] * 3
        with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            after = hashlib.sha256(media).digest()
            for phase in ('timenative', 'timefuse'):
                out = observed(boot(path, 'inline', phase, f'{phase}-{label}'), phase)
                # The older FUSE stat reply need not carry STATX_BTIME.
                assert (out[:-1] if phase == 'timefuse' else out) == (
                    expected[:-1] if phase == 'timefuse' else expected)
                assert hashlib.sha256(media).digest() == after
        if fail is None:
            boot(path, 'inline', 'timenow')
        path.unlink()
    seed.unlink()
    print('PASS explicit ordinary regular-file times and exact cold handback')


if symlink_only:
    symbolic_link_handoff()
    seed = work / 'symlink-create-seed.raw'
    with seed.open('xb') as f:
        f.truncate(96 << 20)
    boot(seed, 'inline', 'seed')
    for kind, fill in [('symlink', 0), ('symlink', 16), ('regular', 0), ('directory', 0)]:
        native_create(seed, kind, fill)
    seed.unlink()
    print('PASS native symbolic link creation, prepared recovery and exact handback')
    raise SystemExit(0)


if symlink_unlink_only:
    last_symlink_unlink()
    raise SystemExit(0)


if times_only:
    explicit_file_times()
    raise SystemExit(0)


def shrink_layout(path, inode, eof):
    # Locate the fixture's selected layout and its existing owned chunks;
    # native and FUSE boots, not this census, authenticate the view.
    raw = path.read_bytes()
    by_key = {}
    layouts = []
    at = raw.find(b'VLOSREC1')
    while at >= 0:
        body = at + 96
        if raw[at + 12:at + 16] == b'\x60\0\0\0':
            record = raw[body:body + u64(raw, at + 24)] if raw[body:body+8] in (b'VFSCMAN2', b'VFSCHNK1') else b''
            if record[:8] == b'VFSCHNK1' and u64(record, 12) == inode:
                by_key[(u64(record, 28), u64(record, 20))] = (at, record)
            elif record[:8] == b'VFSCMAN2' and (u64(record, 12), u64(record, 28)) == (inode, eof):
                layouts.append((u64(raw, at + 16), record))
        at = raw.find(b'VLOSREC1', at + 8)
    assert layouts
    _, layout = max(layouts)
    rows = [layout[at:at+40] for at in range(52, len(layout), 40)]
    selected = [(row, by_key[(u64(row, 0), u64(row, 8))]) for row in rows]
    return selected, sum(version == u64(layout, 20) for _, version in by_key)


def named_resize():
    def make_seed(op):
        path = work / f'{op or "truncate"}-seed.raw'
        with path.open('xb') as f:
            f.truncate(128 << 20)
        boot(path, 'inline', 'truncateseed', f'{op or "truncate"}-seed',
             extra=f'tidefs_length_op={op}' if op else '')
        return path

    extension = extend_baseline or extend_only
    sparse = sparse_only or sparse_baseline
    sparse_resize = sparse_resize_baseline or sparse_resize_only
    hole_write = hole_write_baseline or hole_write_only
    seed = None if extension or sparse or sparse_resize or hole_write else make_seed('shrinkseed' if shrink_only or shrink_baseline else '')
    slots = (282624, 286720, 290816)

    def selectors(path):
        with path.open('rb') as f:
            return [os.pread(f.fileno(), RAW_CHOICE_BYTES, off) for off in slots]

    def run(path, phase, tag, operation, fault=None):
        out = boot(path, 'inline', 'truncate' + phase, f'{tag}-{phase}',
                   fault=fault, extra=f'tidefs_length_op={operation}')
        pairs = re.findall(r'^LENGTH:[a-z]+ errno=\d+ inode=(\d+) guard=(\d+)$', out, re.M)
        assert len(pairs) == 1 and pairs[0][0] != pairs[0][1], pairs
        return pairs[0]

    def cold(path, phase, tag, operation, identity):
        with path.open('rb') as f:
            before = hashlib.file_digest(f, 'sha256').digest()
        assert run(path, phase, tag, operation) == identity
        with path.open('rb') as f:
            assert hashlib.file_digest(f, 'sha256').digest() == before

    if hole_write:
        ops = ('holewriteseed',) if hole_write_baseline else ('holewriteseed', 'holewritesplit', 'holewriteextend')
    elif sparse_resize:
        ops = ('cuthole', 'cliprow') if sparse_resize_baseline else ('cuthole', 'cliprow', 'holeextend')
    elif sparse:
        ops = ('sparseprobe', 'sparseseeded', 'sparsesplit')
    elif extension:
        ops = ('extalign', 'extpartial', 'extagain', 'extshort')
    else:
        ops = ('aligned', 'unaligned') if shrink_only or shrink_baseline else ('otrunc', 'readtrunc', 'fzero', 'pathzero')
    for operation in ops:
        base = make_seed(operation) if extension or sparse or sparse_resize or hole_write else seed
        old = selectors(base)
        assert old == [old[0]] * 3 and old[0] != bytes(RAW_CHOICE_BYTES)
        seq = u64(old[0], 0) + 1
        conf = evidence / f'{operation}-first-normal.conf'
        conf.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                        f'sector = "{slots[seq & 1] // 512}"\n')
        baseline = shrink_baseline or extend_baseline or sparse_baseline or sparse_resize_baseline or hole_write_baseline
        for fault in ((False,) if baseline else (False, True)):
            tag = f'truncate-{operation}-{"prepared" if fault else "ack"}'
            path = work / f'{tag}.raw'
            sp.run(['cp', '--sparse=always', base, path], check=True)
            if baseline:
                with path.open('rb') as f:
                    before = hashlib.file_digest(f, 'sha256').digest()
                ident = run(path, 'refuse', tag, operation)
                with path.open('rb') as f:
                    assert hashlib.file_digest(f, 'sha256').digest() == before
                cold(path, 'coldold', tag, operation, ident)
                path.unlink()
                label = 'hole-write' if hole_write_baseline else 'sparse-resize' if sparse_resize_baseline else 'sparse-first' if sparse_baseline else 'extension' if extend_baseline else 'shrink'
                print(f'PASS named {label} baseline {operation}: unchanged member')
                continue
            ident = run(path, 'fault' if fault else 'ack', tag, operation,
                        f'blkdebug:{conf}:{path}' if fault else None)
            selected = selectors(path)
            new = selected[2]
            assert u64(new, 0) == seq
            if fault:
                assert selected[:2] == old[:2]
                cold(path, 'coldold', tag, operation, ident)
                assert run(path, 'repair', tag, operation) == ident
            assert selectors(path) == [new] * 3
            for phase in ('coldnew', 'fusenew'):
                cold(path, phase, tag, operation, ident)
            if shrink_only:
                target = int(ident[0]); eof = 131072 + (317 if operation == 'unaligned' else 0)
                before, _ = shrink_layout(seed, target, 3 * 131072 + 19)
                after, fresh = shrink_layout(path, target, eof)
                assert len(before) == 4 and len(after) == (2 if operation == 'unaligned' else 1)
                assert after[0] == before[0] # same full prefix row and raw location
                rewrites = int(operation == 'unaligned')
                if rewrites:
                    assert len(after[1][1][1]) == 44 + 317
                    assert after[1][1][1][44:] == before[1][1][1][44:44+317]
                # Count staged payloads too, not only the retained references.
                assert fresh == rewrites
                print(f'{operation}: retained first object, {rewrites} boundary payload replacements')
                if not fault:
                    assert run(path, 'refill', tag, operation) == ident
                    assert u64(selectors(path)[2], 0) == seq + 1
                    for phase in ('coldrefill', 'fuserefill'):
                        cold(path, phase, tag, operation, ident)
            if extend_only:
                grain = 131072
                old_size = (1 if operation == 'extagain' else 2) * grain + (0 if operation == 'extalign' else 317)
                target = int(ident[0]); eof = old_size + 79 if operation == 'extshort' else 4 * grain + 17
                before, _ = shrink_layout(base, target, old_size)
                after, fresh = shrink_layout(path, target, eof)
                whole, tail = divmod(old_size, grain)
                assert len(after) == len(before) == whole + bool(tail)
                assert before[:whole] == after[:whole]
                assert fresh == bool(tail)
                if tail:
                    pad = min(eof - old_size, grain - tail)
                    assert after[-1][1][1][44:] == before[-1][1][1][44:] + bytes(pad)
                print(f'{operation}: retained {whole} full objects, {fresh} padded boundary payloads')
            if sparse_only:
                grain = 131072
                start, size = {'sparseprobe': (1638400, 51200), 'sparseseeded': (9811781, 512),
                               'sparsesplit': (7 * grain - 13, grain)}[operation]
                after, fresh = shrink_layout(path, int(ident[0]), start + size)
                expected = list(range(start // grain, (start + size - 1) // grain + 1))
                assert [u64(row, 0) for row, _ in after] == expected and fresh == len(expected)
                body = b''.join(chunk[44:] for _, (_, chunk) in after)
                assert body == bytes(start % grain) + bytes(1 + (i*37 + i//521) % 251 for i in range(size))
                print(f'{operation}: selected {len(expected)} touched grains, {len(body)} stored payload bytes')
            if sparse_resize_only:
                grain = 131072
                old_eof, eof = {'cuthole': (9812293, 4908378),
                                'cliprow': (8 * grain - 13, 7 * grain + 317),
                                'holeextend': (4908378, 4908378 + 4 * grain + 17)}[operation]
                before, _ = shrink_layout(base, int(ident[0]), old_eof)
                after, fresh = shrink_layout(path, int(ident[0]), eof)
                if operation == 'cliprow':
                    assert len(before) == len(after) == 2 and fresh == 1
                    assert after[0] == before[0] and u64(after[0][0], 0) == 6
                    assert u64(after[1][0], 0) == 7
                    assert len(after[1][1][1]) == 44 + 317
                    assert after[1][1][1][44:] == before[1][1][1][44:44+317]
                else:
                    assert len(before) == int(operation == 'cuthole') and not after and fresh == 0
                print(f'{operation}: selected {len(after)} materialized rows, {fresh} new payloads')
            if hole_write_only:
                grain = 131072
                old_eof, start, count = {'holewriteseed': (166321601, 53220604, 512),
                                         'holewritesplit': (7 * grain + 19, 4 * grain - 7, 17),
                                         'holewriteextend': (6 * grain + 119, 6 * grain + 100, 57)}[operation]
                eof = max(old_eof, start + count)
                prior, _ = shrink_layout(base, int(ident[0]), old_eof)
                # Non-extending edits share the predecessor EOF. The fixture
                # selects the latest layout by sequence from each image.
                after, fresh = shrink_layout(path, int(ident[0]), eof)
                expected = list(range(start // grain, (start + count - 1) // grain + 1))
                assert not prior and fresh == len(expected)
                assert [u64(row, 0) for row, _ in after] == expected
                print(f'{operation}: selected {fresh} new payloads, {sum(len(c) - 44 for _, (_, c) in after)} bytes')
            if operation == 'fzero' and not fault:
                assert run(path, 'empty', tag, operation) == ident
                assert u64(selectors(path)[2], 0) == seq + 1
                assert run(path, 'refill', tag, operation) == ident
                assert u64(selectors(path)[2], 0) == seq + 2
                for phase in ('coldrefill', 'fuserefill'):
                    cold(path, phase, tag, operation, ident)
            path.unlink()
            label = 'hole-write' if hole_write_only else 'sparse-resize' if sparse_resize_only else 'sparse-first' if sparse_only else 'extension' if extend_only else 'shrink' if shrink_only else 'zero-length'
            print(f'PASS named {label} {operation} {"prepared" if fault else "ack"}')
        if extension or sparse or sparse_resize or hole_write:
            base.unlink()
    if seed is not None:
        seed.unlink()


if truncate_only:
    named_resize()
    raise SystemExit(0)


def check_post_intent_reservation():
    slots = (282624, 286720, 290816)
    def choices(raw):
        return [raw[at:at + RAW_CHOICE_BYTES] for at in slots]
    def high_water(raw, start, end):
        found = []
        while start < end and raw[start:start + 8] == b'VLOSREC1':
            size = u64(raw, start + 24)
            if size == 64 and raw[start + 96:start + 104] == b'TFSPGH1\0':
                found.append((start, u64(raw, start + 120)))
            start += 224 + size
            assert start <= end
        assert start == end or raw[start:start + 96] == bytes(96)
        return found
    disk = work / 'refill-cut.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    boot(disk, 'inline', 'whole', 'reservation-predecessor-ack')
    prior = disk.read_bytes()
    a, b, w = choices(prior)
    assert a == b == w and any(a[48:184])
    stop, head = struct.unpack_from('<QQ', a, 136)
    assert prior[stop:stop + 96] == bytes(96)
    prior_markers = high_water(prior, 294912, stop)
    assert prior_markers
    previously = prior_markers[-1][1]
    first_cut = evidence / 'post-intent-generation-before-fold.conf'
    first_cut.write_text('[set-state]\nevent = "flush_to_disk"\nstate = "1"\nnew_state = "2"\n'
                         '[inject-error]\nevent = "write_aio"\nerrno = "5"\nstate = "2"\n')
    boot(disk, 'inline', 'wholefault', 'after-refill-before-new-receipt', fault=f'blkdebug:{first_cut}:{disk}')
    persisted = disk.read_bytes()
    assert choices(persisted) == [a] * 3 and persisted[:stop] == prior[:stop]
    next_stop = stop + 224 + 64
    assert persisted[next_stop:] == prior[next_stop:]
    after = high_water(persisted, stop, next_stop)
    assert len(after) == 1 and after[0][0] == stop and after[0][1] > previously + 4095
    assert u64(persisted, stop + 16) == head + 1 and persisted[next_stop:next_stop + 96] == bytes(96)
    marker = after[0][1]
    del prior, persisted
    with disk.open('rb') as f:
        f.seek(stop)
        record = f.read(next_stop - stop)
    assert len(record) == next_stop - stop
    for tag, damage in [('intact', None), ('body', stop + 96 + 63),
                        ('header', stop), ('footer', stop + 96 + 64)]:
        for access in ('ro', 'rw'):
            path = work / f'reservation-{tag}-{access}.raw'
            sp.run(['cp', '--sparse=always', disk, path], check=True)
            if damage is not None:
                with path.open('r+b', buffering=0) as f:
                    old, = os.pread(f.fileno(), 1, damage)
                    assert os.pwrite(f.fileno(), bytes([old ^ 0x80]), damage) == 1
                    os.fdatasync(f.fileno())
            with path.open('rb') as f:
                preimage = hashlib.file_digest(f, 'sha256').hexdigest()
            out = boot(path, 'inline', f'refillfuse{access}', f'reservation-{tag}-{access}')
            lines = [x for x in out.splitlines() if x.startswith('M3:refill-fuse=')]
            with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                if tag == 'intact' and access == 'rw':
                    assert lines == ['M3:refill-fuse=writer-ack'], out[-6000:]
                    assert media[stop:next_stop] == record
                    assert high_water(media, 294912, len(media))[-1][1] > marker
                    current = choices(media)
                    assert current == [current[0]] * 3 and u64(current[0], 8) > u64(a, 8)
                else:
                    assert hashlib.sha256(media).hexdigest() == preimage
                    assert choices(media) == [a] * 3
                    if tag == 'body':
                        assert lines == ['M3:refill-fuse=pool-denied'], out[-6000:]
                        assert 'checksum mismatch' in out, out[-6000:]
                    elif access == 'rw':
                        assert lines == ['M3:refill-fuse=pool-denied'], out[-6000:]
                        assert 'writable filesystem intent replay requires a zero raw stop header' in out, out[-6000:]
                    else:
                        assert lines == ['M3:refill-fuse=read-only-view'], out[-6000:]
            path.unlink()
    with disk.open('rb') as f:
        before = hashlib.file_digest(f, 'sha256').hexdigest()
    boot(disk, 'inline', 'wholepending', 'after-refill-native-read-only')
    boot(disk, 'inline', 'wholefuse', 'after-refill-fuse-read-only')
    with disk.open('rb') as f:
        assert hashlib.file_digest(f, 'sha256').hexdigest() == before
    retry = work / 'reservation-retry.raw'
    sp.run(['cp', '--sparse=always', disk, retry], check=True)
    # The next cold owner must burn the whole already durable reservation,
    # not reissue it from the older filesystem-selected prefix.
    boot(retry, 'inline', 'wholefault', 'after-second-refill-before-new-receipt', fault=f'blkdebug:{first_cut}:{retry}')
    durable = retry.read_bytes()
    assert choices(durable) == [a] * 3
    observed = high_water(durable, stop, next_stop + 224 + 64)
    assert len(observed) == 2 and observed[0] == (stop, marker)
    assert observed[1][0] == next_stop and observed[1][1] >= marker + 4096
    assert durable[next_stop + 224 + 64:next_stop + 224 + 64 + 96] == bytes(96)
    del durable
    boot(retry, 'inline', 'wholefold', 'after-second-refill-fold-retry')
    with retry.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        folded = choices(media)
        assert folded[0] == folded[1] == folded[2]
        assert u64(folded[0], 8) > u64(a, 8) and not any(folded[0][48:184])
    boot(retry, 'inline', 'wholeselected', 'after-retry-covering-root-readback')
    with disk.open('r+b', buffering=0) as f:
        x = os.pread(f.fileno(), 1, stop + 96 + 63)
        assert len(x) == 1
        assert os.pwrite(f.fileno(), bytes([x[0] ^ 0x80]), stop + 96 + 63) == 1
        os.fdatasync(f.fileno())
    boot(disk, 'inline', 'wholerefuse', 'damaged-post-intent-reservation-refused')
    (evidence / 'verified-reservation.txt').write_text(
        f'receipt={u64(a, 8)} selected-head={head} stop={stop}\n'
        f'prior-reservation={previously} post-intent-reservation={marker}\n')
    retry.unlink()
    disk.unlink()
    print('PASS mounted cut after a durable generation reservation without a successor receipt')


if refill_frontier_only:
    check_post_intent_reservation()
    raise SystemExit(0)


if overwrite_faults_only:
    disk = work / 'overwrite-faults-seed.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    fault_arms(disk)
    disk.unlink()
    raise SystemExit(0)


if read_only_prefix_only:
    read_only_fuse_prefix()
    raise SystemExit(0)


if owner_output_only:
    disk = work / 'owner-output.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    boot(disk, 'inline', 'owneroutput')
    boot(disk, 'inline', 'owned')
    disk.unlink()
    raise SystemExit(0)


def damage_mounted_chunk(disk, component="body", shape="inline"):
    with disk.open('r+b', buffering=0) as f, mmap.mmap(f.fileno(), 0) as image:
        targets = dict(fixture_targets(image, shape))
        payload = targets['first-data-chunk' if shape == 'sparse' else 'content-chunk']
        length = u64(image, payload - 96 + 24)
        offsets = {'body': payload + 44, 'header': payload - 96 + 40,
                   'footer': payload + length, 'trailer': payload + length + 16 + 48}
        offset = offsets[component] if component != 'later-batch' else payload + 32768
        original = hashlib.sha256(image).digest()
        saved = image[offset]
        damaged = None

        def damage():
            nonlocal damaged
            image[offset] ^= 0x80
            image.flush()
            os.fsync(f.fileno())
            damaged = hashlib.sha256(image).digest()

        try:
            console = boot(disk, shape, 'livedamagedread', f'live-damaged-{component}', intervene=damage)
            if shape == 'sparse':
                assert 'M3:ordinary-native-verified-window-reused' in console
                assert 'M3:ordinary-native-damaged-extent-neighbors-unpublished' in console
            assert damaged is not None and hashlib.sha256(image).digest() == damaged
        finally:
            image[offset] = saved
            image.flush()
            os.fsync(f.fileno())
        assert hashlib.sha256(image).digest() == original


if live_read_only:
    for shape in ('inline', 'sparse'):
        disk = work / f'live-read-{shape}.raw'
        with disk.open('xb') as f:
            f.truncate(96 << 20)
        boot(disk, shape, 'seed')
        if shape == 'inline':
            for component in ('body', 'header', 'footer', 'trailer'):
                damage_mounted_chunk(disk, component)
        else:
            damage_mounted_chunk(disk, 'later-batch', shape)
        boot(disk, shape, 'native')
    raise SystemExit(0)


def native_directory_move(shape, across, replace):
    slots = (282624, 286720, 290816)
    tag = f'dir-move-{across}'
    seed = work / f'{shape}-{tag}-seed.raw'

    def run(disk, phase, label, fault=None):
        log = boot(disk, shape, 'dirmove' + phase, f'{tag}-{label}', fault,
                   extra=f'tidefs_dir_move_across={across} tidefs_dir_move_replace={int(replace)}')
        return re.findall(r'^M3:dir-move source=(\d+) guard=(\d+) victim=(\d+)$', log, flags=re.MULTILINE)

    def selectors(disk):
        with disk.open('rb') as f:
            return [os.pread(f.fileno(), RAW_CHOICE_BYTES, off) for off in slots]

    def digest(disk):
        with disk.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').digest()

    with seed.open('xb') as f:
        f.truncate(128 << 20)
    run(seed, 'seed', 'seed')
    identity = run(seed, 'old', 'before')
    assert len(identity) == 1 and identity[0][0] != identity[0][1]
    victim = int(identity[0][2])
    assert (victim > 0) == replace and identity[0][2] not in identity[0][:2]
    moved = [(identity[0][0], identity[0][1], '0')]
    old = selectors(seed)
    generation, birth = struct.unpack_from('<QQ', old[0])
    assert old == [old[0]] * 3
    for armed in (False, True):
        label = 'prepared' if armed else 'acknowledged'
        disk = work / f'{shape}-{tag}-{label}.raw'
        sp.run(['cp', '--sparse=always', seed, disk], check=True)
        fault = None
        if armed:
            cfg = evidence / f'{shape}-{tag}-selector-fault.conf'
            cfg.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                           f'sector = "{slots[(generation + 1) & 1] // 512}"\n')
            fault = f'blkdebug:{cfg}:{disk}'
        assert run(disk, 'fault' if armed else 'live', label, fault) == identity
        staged = selectors(disk)
        witness = staged[2]
        assert u64(witness, 0) == generation + 1 and u64(witness, 8) > birth
        if armed:
            assert staged[:2] == old[:2]
            unchanged = digest(disk)
            assert run(disk, 'old', 'prepared-old') == identity
            assert selectors(disk) == staged and digest(disk) == unchanged
            broken = work / f'{shape}-{tag}-damaged.raw'
            sp.run(['cp', '--sparse=always', disk, broken], check=True)
            with broken.open('r+b') as f, mmap.mmap(f.fileno(), 0) as image:
                # Damage the moved directory's newly written header, not a
                # shared child page. Leave all receipts and selectors alone.
                cursor, candidates = 294912, []
                while image[cursor:cursor + 8] == b'VLOSREC1':
                    seq, length = struct.unpack_from('<QQ', image, cursor + 16)
                    body = cursor + 96
                    if (birth < seq <= u64(witness, 8) and image[body:body + 8] == b'VFSDIRS1'
                            and u64(image, body + 12) == int(identity[0][0])):
                        candidates.append(body + 20)
                    cursor += 224 + length
                assert len(candidates) == 1, candidates
                image[candidates[0]] ^= 0x80
                image.flush()
                os.fsync(f.fileno())
            unchanged = digest(broken)
            assert not run(broken, 'refuse', 'prepared-damaged')
            assert selectors(broken) == staged and digest(broken) == unchanged
            broken.unlink()
            assert run(disk, 'repair', 'prepared-repaired') == moved
        assert selectors(disk) == [witness] * 3
        unchanged = digest(disk)
        assert run(disk, 'new', f'{label}-native') == moved
        assert run(disk, 'fuse', f'{label}-fuse') == moved
        assert digest(disk) == unchanged
        disk.unlink()
    seed.unlink()


if dir_move_only:
    for shape in ('inline', 'indexed'):
        for across in (0, 1):
            native_directory_move(shape, across, dir_replace)
            action = 'replacement' if dir_replace else 'vacant move'
            print(f'PASS native directory {action} across={across} shape={shape}')
    raise SystemExit(0)


def native_exchange(shape, across, pair):
    slots = (282624, 286720, 290816)
    tag = f'exchange-{shape}-{across}-{pair}'
    seed = work / f'{tag}-seed.raw'

    def digest(disk):
        with disk.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').digest()

    def selectors(disk):
        with disk.open('rb') as f:
            return [os.pread(f.fileno(), RAW_CHOICE_BYTES, off) for off in slots]

    def run(disk, phase, label, fault=None):
        paced = digest if phase in ('live', 'fault') else None
        output = boot(disk, shape, 'exchange' + phase, f'{tag}-{label}', fault,
                      extra=f'tidefs_exchange_cross={across} tidefs_exchange_pair={pair}',
                      exchange_digest=paced)
        if phase in ('seed', 'refuse'):
            return None
        mode = {'live': 'live', 'fault': 'fault', 'old': 'old'}.get(phase, 'cold')
        identity = re.findall(rf'^HELD:{mode} a=(\d+) b=(\d+) guard=(\d+)$', output, re.M)
        assert len(identity) == 1 and len(set(identity[0])) == 3, output[-6000:]
        return identity[0]

    with seed.open('xb') as f:
        f.truncate(128 << 20)
    run(seed, 'seed', 'seed')
    identity = run(seed, 'old', 'before')
    old = selectors(seed)
    assert old == [old[0]] * 3
    generation, birth = struct.unpack_from('<QQ', old[0])
    for armed in (False, True):
        label = 'prepared' if armed else 'acknowledged'
        disk = work / f'{tag}-{label}.raw'
        sp.run(['cp', '--sparse=always', seed, disk], check=True)
        fault = None
        if armed:
            cfg = evidence / f'{tag}-selector-fault.conf'
            cfg.write_text('[inject-error]\nevent = "write_aio"\nerrno = "5"\n'
                           f'sector = "{slots[(generation + 1) & 1] // 512}"\n')
            fault = f'blkdebug:{cfg}:{disk}'
        assert run(disk, 'fault' if armed else 'live', label, fault) == identity
        staged = selectors(disk)
        witness = staged[2]
        assert u64(witness, 0) == generation + 1 and u64(witness, 8) > birth
        if armed:
            assert staged[:2] == old[:2]
            unchanged = digest(disk)
            assert run(disk, 'old', 'prepared-old') == identity
            assert selectors(disk) == staged and digest(disk) == unchanged
            broken = work / f'{tag}-damaged.raw'
            sp.run(['cp', '--sparse=always', disk, broken], check=True)
            with broken.open('r+b') as f, mmap.mmap(f.fileno(), 0) as image:
                cursor, candidates = 294912, []
                # Lose one byte of a newly staged inode, not a shared object.
                while image[cursor:cursor + 8] == b'VLOSREC1':
                    seq, length = struct.unpack_from('<QQ', image, cursor + 16)
                    body = cursor + 96
                    if (birth < seq <= u64(witness, 8) and image[body:body + 8] == b'VFSINOD1'
                            and u64(image, body + 12) == int(identity[0])):
                        candidates.append(body + 68)
                    cursor += 224 + length
                assert len(candidates) == 1, candidates
                image[candidates[0]] ^= 0x80
                image.flush()
                os.fsync(f.fileno())
            unchanged = digest(broken)
            run(broken, 'refuse', 'prepared-damaged')
            assert selectors(broken) == staged and digest(broken) == unchanged
            broken.unlink()
            assert run(disk, 'repair', 'prepared-repaired') == identity
        assert selectors(disk) == [witness] * 3
        unchanged = digest(disk)
        assert run(disk, 'new', f'{label}-native') == identity
        assert run(disk, 'fuse', f'{label}-fuse') == identity
        assert selectors(disk) == [witness] * 3 and digest(disk) == unchanged
        disk.unlink()
    seed.unlink()


if exchange_only:
    for shape in ('inline', 'indexed'):
        for across in (0, 1):
            for pair in ('rr', 'dr', 'dd', 'rs'):
                native_exchange(shape, across, pair)
                print(f'PASS native namespace exchange across={across} pair={pair} shape={shape}')
    raise SystemExit(0)


for shape in (() if cross_only or link_only or unlink_only else ('inline', 'indexed', 'sparse')):
    disk = work / f'{shape}.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, shape, 'seed')
    boot(disk, shape, 'native')
    if shape == 'inline':
        if not admission_only:
            damage_mounted_chunk(disk)
        boot(disk, shape, 'owned')
        if block is not None and not admission_only:
            native_block_publication(disk)
            prepared_pool_root(disk)
    with disk.open('r+b') as fh, mmap.mmap(fh.fileno(), 0) as image:
        original = hashlib.sha256(image).digest()
        for tag, payload in list(fixture_targets(image, shape)):
            previous = image[payload]
            try:
                image[payload] ^= 0x80
                image.flush()
                os.fsync(fh.fileno())
                output = boot(disk, shape, 'corrupt', tag + '-damaged')
                assert f'ordinary member: payload checksum mismatch at {payload}' in output, output[-6000:]
            finally:
                image[payload] = previous
                image.flush()
                os.fsync(fh.fileno())
            assert hashlib.sha256(image).digest() == original
    boot(disk, shape, 'reopen')
    if admission_only:
        continue

    if shape == 'inline':
        native_whole_fold(disk)
        native_live_fold(disk)
        native_metadata_sync(disk)
        native_retained_frontier(disk)
        native_create(disk, 'directory')
        native_create(disk, 'regular')
        native_create(disk, 'regular', fill=4)
        native_create(disk, 'directory', fill=5)
        # 16 x 249 + 32 = 4016 bytes; the next entry splits this leaf.
        native_create(disk, 'regular', fill=16)
        # Already branched: insert into the left leaf, keeping the right.
        native_create(disk, 'directory', fill=20)
        # Three successive byte splits on the right force an AVL rotation.
        native_create(disk, 'directory', fill=36)
        native_create(disk, 'rename')
        native_create(disk, 'rename', fill=20)
        native_create(disk, 'unlink')
        native_create(disk, 'unlink', fill=20)
        native_create(disk, 'replace')
        native_create(disk, 'replace', fill=20)
        native_create(disk, 'rmdir')
        native_create(disk, 'rmdir', fill=20)
        native_growth(disk)
        fault_arms(disk)
        for phase in ('write', 'cut'):
            changed = work / f'{phase}.raw'
            sp.run(['cp', '--sparse=always', disk, changed], check=True)
            boot(changed, shape, phase)
            boot(changed, shape, 'pending', phase + '-pending')
            if phase == 'cut':
                native_partial_fold(changed)
                selected_payload_damage(changed)
                selected_before_retirement(changed)
            boot(changed, shape, 'replay', phase + '-replay')
            boot(changed, shape, 'folded', phase + '-folded')

if admission_only:
    raise SystemExit(0)

if not link_only and not unlink_only:
    for replace in (False, True):
        for fill in (0, 20):
            native_cross_rename(fill, replace)
            print(f'PASS cross-directory {"replacement" if replace else "vacant"} rename fill={fill}')
    for link in ('replacealiasone', 'replacealiastwo'):
        for fill in (0, 20):
            native_cross_rename(fill, True, link)
            print(f'PASS ordinary native replacement with surviving link {link} fill={fill}')
    for link in ('movealiasone', 'movealiastwo'):
        for fill in (0, 20):
            native_cross_rename(fill, False, link)
            print(f'PASS ordinary native move of one source alias {link} fill={fill}')
if not cross_only and not unlink_only:
    for link in ('same', 'cross'):
        for fill in (0, 20):
            native_cross_rename(fill, False, link)
            print(f'PASS ordinary native hard link {link}-parent fill={fill}')

if not cross_only and not link_only:
    for link in ('unlinksame', 'unlinkcross'):
        for fill in (0, 20):
            native_cross_rename(fill, False, link)
            print(f'PASS ordinary native alias unlink {link} fill={fill}')
if unlink_only:
    # The same public callback still needs its two final-link regressions.
    disk = work / 'last-link.raw'
    with disk.open('xb') as f:
        f.truncate(96 << 20)
    boot(disk, 'inline', 'seed')
    for fill in (0, 20):
        native_create(disk, 'unlink', fill=fill)
        print(f'PASS ordinary native final unlink fill={fill}')
    disk.unlink()
