import importlib.util
import os
import shutil
import subprocess as sp
import sys
from pathlib import Path
from types import SimpleNamespace

here = Path.cwd()
qa = here.parent.parent
p = qa / 'mirror-shared-prepare-landed'
spec = importlib.util.spec_from_file_location('powercut', p / 'validation/power-cut/run.py')
lib = importlib.util.module_from_spec(spec); spec.loader.exec_module(lib)
import inspect
code = inspect.getsource(lib.boot).replace("deadline = time.monotonic() + seconds", "deadline = time.monotonic() + max(seconds, 300)")
exec(compile(code, "<qa-boot-timeout>", "exec"), lib.__dict__)
cli_control = here.parent / 'control-profile/bin/tidefsctl'
zfs_pkg = qa / 'owner-signal-landed/named-zvol/zfs-tools/sbin'
kernel = '7.0.0-44-generic'
options = SimpleNamespace(ordinary_ublk_fence=False, ordinary_ublk_reuse=False,
    ordinary_ublk_receipt_witness=False, ordinary_fuse_snapshots=False,
    ordinary_ublk_map=False, ordinary_ublk_status=False, ordinary_ublk_siblings=False,
    ordinary_ublk_startup=False, volume_snapshot_scrub=True, import_pid_reuse=False,
    ordinary_fuse_pressure=False, mixed_pressure=False, mixed_resize_pressure=False,
    mixed_hold_pressure=False, mixed_pressure_mirror=False, raw_inventory_fence=False,
    mixed_export=False, mixed_shutdown=False, kernel=f'/boot/vmlinuz-{kernel}')

def build_artifacts(label, cli=None):
    work = here / label
    work.mkdir()
    root = work / 'initrd'; root.mkdir()
    for name in ('bin','dev','proc','sys','etc','run','tmp'):
        (root / name).mkdir()
    files = [('/usr/bin/busybox', 'bin/busybox'), ('init', 'init'), ('consumer', 'bin/consumer')]
    if cli:
        module = Path(Path('/home/ubuntu/tidefs-s6/kvm-probe.path').read_text().strip()) / 'ublk_drv.ko'
        files += [(module, 'ublk.ko'), ('stall.so', 'stall.so'), (cli, 'bin/tidefsctl')]
        runtime = lib.elf_runtime_paths(cli)
    else:
        tools = [zfs_pkg / x for x in ('zpool','zfs')]
        files += [(x, 'bin/' + x.name) for x in tools]
        runtime = set().union(*(lib.elf_runtime_paths(x) for x in tools))
        for name in ('spl', 'zfs'):
            with (root / (name + '.ko')).open('wb') as out:
                sp.run(['zstd','-dc',f'/lib/modules/{kernel}/ubuntu/dkms/zfs/{name}.ko.zst'], stdout=out, check=True)
    files += [(x, x.relative_to('/')) for x in runtime]
    for src, dst in files:
        dst = root / dst; dst.parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile(src, dst); dst.chmod(0o755)
    (root / 'test-key').write_text(os.urandom(32).hex())
    with (work / 'boot.cpio').open('wb') as out:
        sp.run(['cpio','--null','--quiet','-o','-H','newc'], cwd=root, input=('\0'.join('./'+str(x.relative_to(root)) for x in sorted(root.rglob('*')))+'\0').encode(), stdout=out, check=True)
    sp.run(['gzip','-1',work/'boot.cpio'], check=True)
    shutil.rmtree(root)
    return work


def receipt_at(media, *, birth=None, generation=None):
    cursor = 0
    rows = []
    while (cursor := media.find(b'TFSPRC3\0', cursor)) != -1:
        h = media[cursor-96:cursor]
        if (h[:8] == b'VLOSREC1' and h[15] == 2 and h[56:64] == b'TFSPRCPT'
            and (birth is None or int.from_bytes(h[16:24], 'little') == birth)
            and (generation is None or int.from_bytes(media[cursor+48:cursor+56], 'little') == generation)):
            rows.append(cursor)
        cursor += 8
    row, = rows
    return row


def boot_directions(work):
    import mmap
    options.artifacts = work
    for mode in ('select-a', 'select-b', 'fault-a', 'fault-b'):
        disks = [work / f'{mode}-{member}.raw' for member in 'ab']
        for disk in disks:
            with disk.open('xb') as f: f.truncate(128 << 20)
        if mode.startswith('fault-'):
            phase = 'a-write' if mode.endswith('a') else 'b-sync'
            expected = (f'M2:selector-primary-{phase}-eio', 'M2:selector-peer-pair-durable-after-eio',
                        'M2:selector-flush-refused-and-fenced')
            lines = lib.boot(options, mode, disks[0], members=disks[1:], expect=expected,
                             forbid=('M2:unexpected-ack',))
            if sorted(lines.index(s) for s in expected) != [lines.index(s) for s in expected]:
                raise RuntimeError('flush error returned before the peer was joined')
        else:
            lib.boot(options, mode, disks[0], members=disks[1:],
                     cut_when=('M2:exact-first-selector-' + mode[-1],), forbid=('M2:unexpected-ack',))
            index = 0 if mode.endswith('a') else 1
            with disks[index].open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                slots = [media[o:o+80] for o in (282624, 286720)]
                before, after = sorted(slots, key=lambda x: int.from_bytes(x[:8], 'little'))
                if int.from_bytes(before[:8], 'little') + 1 != int.from_bytes(after[:8], 'little'):
                    raise RuntimeError('wanted exactly one selecting copy')
                old_row = receipt_at(media, birth=int.from_bytes(before[8:16], 'little'))
                old_len = int.from_bytes(media[old_row-72:old_row-64], 'little')
                prior = media[old_row:old_row+old_len]
                row = receipt_at(media, birth=int.from_bytes(after[8:16], 'little'))
                length = int.from_bytes(media[row-72:row-64], 'little')
                successor = media[row:row+length]
                generation = int.from_bytes(successor[48:56], 'little')
            peer = disks[1-index]
            with peer.open('r+b') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_WRITE) as media:
                left, right = [media[o:o+80] for o in (282624, 286720)]
                if left != right or left[:8] != before[:8]:
                    raise RuntimeError('peer did not retain the exact prior selector generation')
                old_row = receipt_at(media, birth=int.from_bytes(left[8:16], 'little'))
                old_len = int.from_bytes(media[old_row-72:old_row-64], 'little')
                row = receipt_at(media, generation=generation)
                length = int.from_bytes(media[row-72:row-64], 'little')
                if (media[old_row:old_row+old_len] != prior or media[row:row+length] != successor):
                    raise RuntimeError('member choices did not bind the same predecessor and successor bytes')
                row += 76
                original = media[row]; media[row] ^= 0x80
                media.flush(); os.fsync(f.fileno())
                lib.boot(options, 'refuse', disks[0], members=disks[1:], console=mode+'-damaged',
                         expect=('M2:damaged-lagging-prepare-refused',))
                media[row] = original; media.flush(); os.fsync(f.fileno())
        lib.boot(options, 'recover', disks[0], members=disks[1:], console=mode+'-reopen',
                 expect=('M2:exact-64MiB',))
        for disk in disks: disk.unlink()


if sys.argv[1] != 'directions': raise SystemExit('invalid mode')
cli = Path(sys.argv[2])
boot_directions(build_artifacts('directions', cli))
