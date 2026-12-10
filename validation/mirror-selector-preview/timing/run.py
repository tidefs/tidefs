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
cli_control = here.parent / 'control-built/bin/tidefsctl'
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

def boot(work, label, mode, paths=None, *, cut=False):
    if paths is None:
        paths = tuple(work / f'{label}-{member}.raw' for member in 'ab')
        for path in paths:
            with path.open('xb') as f: f.truncate(1 << 30)
    options.artifacts = work
    phase = 'M2:mirrored-dependency-member-b-sealed' if cut else 'M2:exact-64MiB'
    if mode == 'fault': phase = 'M2:mirrored-dependency-flush-refused-and-fenced'
    seen = lib.boot(options, mode, paths[0], members=paths[1:], console=label,
        cut_when=(phase,) if cut else (), expect=() if cut else (phase,),
        forbid=('M2:unexpected-ack',))
    if mode == "fault" and seen.count("M2:mirrored-dependency-member-b-injected") != 1:
        raise RuntimeError("no unique dependency sync fault")
    print(label, mode, phase, flush=True)
    for s in seen:
        if s.startswith(('M2:member-stats','M2:durable-overwrite','zfs-')): print(s, flush=True)
    if mode in ('ublk','zfs') or mode == 'recover':
        for path in paths: path.unlink()
    return paths

mode = sys.argv[1]
if mode == 'smoke':
    c = build_artifacts('control-smoke', cli_control); boot(c, 'control', 'ublk')
    z = build_artifacts('zfs-smoke'); boot(z, 'zfs', 'zfs')
else:
    cli = Path(sys.argv[2])
    if mode == 'candidate':
        a = build_artifacts('preview', cli); boot(a, 'preview', 'ublk')
        for probe in ('cut','fault'):
            paths = boot(a, probe, probe, cut=(probe == 'cut'))
            boot(a, probe + '-cold', 'recover', paths)
    elif mode == 'zfs-smoke':
        a = build_artifacts('zfs-smoke-v2'); boot(a, 'zfs', 'zfs')
    elif mode == 'fault-only':
        a = build_artifacts('fault-recheck', cli)
        paths = boot(a, 'fault', 'fault')
        boot(a, 'fault-cold', 'recover', paths)
    elif mode == 'landed':
        a = build_artifacts('landed', cli); boot(a, 'landed', 'ublk')
        for probe in ('cut','fault'):
            paths = boot(a, probe, probe, cut=(probe == 'cut'))
            boot(a, probe + '-cold', 'recover', paths)
    elif mode == 'paired':
        stores = {'candidate': build_artifacts('paired-candidate', cli),
                  'control': build_artifacts('paired-control', cli_control),
                  'zfs': build_artifacts('paired-zfs')}
        for pair, order in enumerate((('control','candidate','zfs'),('zfs','candidate','control'),('candidate','control','zfs')), 1):
            for k in order: boot(stores[k], f'pair{pair}-{k}', 'zfs' if k == 'zfs' else 'ublk')
    else: raise SystemExit('invalid mode')
