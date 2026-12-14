#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the default TideFS and OpenZFS archive mounts after identical guest cuts."""
import argparse
from collections import Counter
from importlib.util import module_from_spec, spec_from_file_location
import hashlib
import json
import os
from pathlib import Path
import selectors
import shutil
import signal
import stat
import subprocess as sp
import tempfile
import time

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
KERNEL = '6.8.0-147-generic'
GIB = 1 << 30
TAR_DIGEST = 'c5040264a2663f3e0fe0963c4518d54e6292f1a84a7279144ac00ed1079d9df5'
CUT = b'QA CUT after acknowledged file and directory fsyncs'
OK = b'QA exit 0'
OWNER = b'QA exact owner SIGKILL exit 137'
# Archive digest, canonical name/type/byte oracle digest, inode-stat oracle digest.
INPUTS = {
    870400: ('26856cd0992c0554c48b31faa43158e2328b2b69f569c19d3860af302c4db129',
             '3d970c67782f7b2d70e4c07b7a4c7f3a2fe4d76744f3de69ac2db3039fabbfbd',
             '82683e5ac7baecd414dcce9730e011bace70b794e68bfc00e9338f83a6ca32d6'),
    46540800: ('50cdfc72ff92e1e0beb9ae9902c5e1739897e3004358158df0ef2ba945d82149',
               'c0728d839ad7e68314d8b650a8592080195103d67711518ed5f93dbe9b9fae3a',
               'c452ed2a99db702658b2c73fff6ed6e8290dd864c092b4246911fc2b92e4d8fd'),
    1643110400: ('71767481d9ccac15ba209c5f082e2d4b1c144f99019acd2a5569f2599b86b349',
                 '332a942df83ad3d06fb28b005112f57a89e06e495520374c9fd8237add6bd1f8',
                 'd81892e9727c7b562e77df4b442bdc2738ca246af38e7529be69a7e325155cd6'),
}


def load(name, path):
    spec = spec_from_file_location(name, path)
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def require_digest(path, expected):
    actual = digest(path)
    if actual != expected:
        raise ValueError(f'{path}: wrong SHA-256: {actual}')


def require_room(path, length, probe_only):
    # Worst case: allocate all 12 GiB of one carrier plus staging. Multiply
    # once and leave operating headroom; any retained failed arm is charged
    # to free space before the next arm.
    # Probes never open a mounted carrier. Allow 2 GiB for staging, hashes,
    # consoles and the sparse partition table, at 1.5x with 22 GiB unused.
    gib = 25 if probe_only else 43 if length == 1643110400 else 39
    fs = os.statvfs(path)
    if fs.f_bavail * fs.f_frsize <= gib * GIB:
        raise ValueError(f'{path}: need more than {gib} GiB available')


def stage(root, cli, cli_digest, archive, length, pins, unpack_budget):
    check = load('archive_check', REPO / 'scripts/tidefs-source-tree-check.py')
    inode = load('inode_stat', HERE / 'verify-inode-stat.py')
    elf_paths = load('power_cut', REPO / 'validation/power-cut/run.py').elf_runtime_paths
    arch_digest, row_digest, inode_digest = pins
    files = {
        cli: 'bin/tidefsctl', Path('/usr/bin/python3.12'): 'usr/bin/python3.12',
        Path('/usr/bin/tar'): 'usr/bin/tar', Path('/usr/sbin/zpool'): 'usr/sbin/zpool',
        Path('/usr/sbin/zfs'): 'usr/sbin/zfs',
    }
    with tempfile.TemporaryDirectory(prefix='initrd-', dir=root) as tmp:
        out = Path(tmp)
        os.chmod(out, 0o755)
        for name in ('bin', 'dev', 'proc', 'sys', 'work', 'mnt', 'etc', 'root', 'run', 'tmp'):
            (out / name).mkdir(mode=0o755)

        def copy(src, dest):
            target = out / dest
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, target)
            target.chmod(0o755 if os.access(src, os.X_OK) else 0o644)

        copy(HERE / 'archive-init', 'init')
        (out / 'init').chmod(0o755)
        copy(Path('/usr/bin/busybox'), 'bin/busybox')
        for name in ('sh', 'mount', 'umount', 'poweroff', 'insmod', 'sleep', 'grep',
                     'sha256sum', 'uname', 'stat', 'cat', 'kill'):
            (out / 'bin' / name).symlink_to('busybox')
        for src, dest in files.items():
            copy(src, dest)
        require_digest(out / 'bin/tidefsctl', cli_digest)
        require_digest(out / 'usr/bin/tar', TAR_DIGEST)

        python = Path('/usr/lib/python3.12')
        for src in python.rglob('*'):
            if src.is_file() and not src.is_symlink() and '__pycache__' not in src.parts:
                copy(src, src.relative_to('/'))
        libs = {lib for src in files for lib in elf_paths(str(src))}
        # Extension modules have no PT_INTERP; use the interpreter used by
        # guest Python to resolve their dependency paths.
        for src in (python / 'lib-dynload').glob('*.so'):
            listing = sp.check_output(['/lib64/ld-linux-x86-64.so.2', '--list', src], text=True)
            for line in listing.splitlines():
                if 'not found' in line:
                    raise RuntimeError(line)
                path = line.strip().rsplit('=>', 1)[-1].strip().rsplit(' (', 1)[0]
                if path.startswith('/'):
                    libs.add(Path(path))
        for lib in sorted(libs):
            copy(lib, lib.relative_to('/'))
        for name in ('spl', 'zfs'):
            src = Path('/lib/modules') / KERNEL / 'kernel/zfs' / (name + '.ko.zst')
            sp.run(['/usr/bin/zstd', '-q', '-d', src, '-o', out / (name + '.ko')], check=True)
        work = out / 'work'
        check.make_manifest(archive, work / 'first.json')
        require_digest(work / 'first.json', row_digest)
        fields = inode.expected_stat(archive)
        (work / 'inode-stat.json').write_text(json.dumps(fields, sort_keys=True) + '\n')
        require_digest(work / 'inode-stat.json', inode_digest)
        (work / 'archive-spec').write_text(f'{length // 512} {arch_digest} {unpack_budget}\n')
        for path, dest in ((REPO / 'scripts/tidefs-source-tree-check.py', 'check.py'),
                           (HERE / 'archive-guest.py', 'archive-guest.py'),
                           (HERE / 'verify-inode-stat.py', 'verify-inode-stat.py')):
            copy(path, 'work/' + dest)
        checked = [*(f'work/{n}' for n in ('first.json', 'inode-stat.json', 'archive-spec',
                                           'check.py', 'archive-guest.py', 'verify-inode-stat.py')),
                   'bin/tidefsctl', 'usr/bin/tar']
        (work / 'inputs.sha256').write_text(''.join(f'{digest(out / n)}  /{n}\n' for n in checked))
        (work / 'test-key').write_text(os.urandom(32).hex())
        (work / 'test-key').chmod(0o600)
        (out / 'etc/hostid').write_bytes(bytes.fromhex('e5396a71'))
        (out / 'etc/mtab').symlink_to('/proc/self/mounts')
        (out / 'etc/passwd').write_text('root:x:0:0:root:/root:/bin/sh\n')
        (out / 'etc/group').write_text('root:x:0:\n')
        with (root / 'boot.cpio').open('xb') as f:
            names = sorted('./' + str(p.relative_to(out)) for p in out.rglob('*'))
            sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=out,
                   input=('\0'.join(names) + '\0').encode(), stdout=f, check=True)
        sp.run(['gzip', '-1', root / 'boot.cpio'], check=True)
        return json.loads((work / 'first.json').read_text()), digest(work / 'inode-stat.json')


def sample():
    paths = ('/proc/stat', '/proc/pressure/cpu', '/proc/pressure/io')
    return {p: Path(p).read_text().splitlines()[:2] for p in paths}


def run_vm(boot, archive, expected, backend, phase, disk, logpath):
    files = {k: v for k, v in expected.items() if v[0] == "file"}
    counts = Counter(value[0] for value in expected.values())
    want = hashlib.sha256()
    for name, row in files.items():
        want.update(name.encode() + b"\0" + bytes.fromhex(row[3]))
    want_bytes = [len(files), sum(v[2] for v in files.values()), want.hexdigest()]
    full = len(files) == 92939
    argv=['qemu-system-x86_64','-machine','q35,accel=kvm','-cpu','host','-smp','2','-m','2048',
          '-no-user-config','-nodefaults','-display','none','-nic','none','-monitor','none',
          '-serial','stdio','-no-reboot','-kernel',f'/boot/vmlinuz-{KERNEL}','-initrd',str(boot),
          '-append',f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 qa_backend={backend} qa_phase={phase}',
          '-drive',f'if=none,id=carrier,format=raw,file={disk},cache=none,aio=threads',
          '-device','virtio-blk-pci,drive=carrier,serial=tidefs-qa-crash',
          '-drive',f'if=none,id=archive,format=raw,file={archive},readonly=on,cache=none,aio=threads',
          '-device','virtio-blk-pci,drive=archive,serial=tidefs-qa-input']
    seen=[]; pending=b''; edge=None; prev=sample()
    if phase == 'probe':
        budget = 300 if full else 120
    elif phase == 'write' and full:
        budget = 2100
    else:
        budget = 1200 if full else 450
    with logpath.open('xb') as log, selectors.DefaultSelector() as poll:
        vm=sp.Popen(argv,stdin=sp.DEVNULL,stdout=sp.PIPE,stderr=sp.STDOUT)
        try:
            poll.register(vm.stdout,selectors.EVENT_READ)
            deadline=time.monotonic()+budget
            while True:
                left=deadline-time.monotonic()
                if left<=0 or not poll.select(left): raise TimeoutError(f'{logpath.name} guest cutoff')
                b=os.read(vm.stdout.fileno(),65536)
                if not b: break
                log.write(b);log.flush()
                *rows,pending=(pending+b).split(b'\n')
                for line in rows:
                    line=line.rstrip(b'\r');seen.append(line)
                    if line==CUT:
                        if phase!='write' or edge is not None: raise RuntimeError('unexpected cut marker')
                        edge=time.monotonic();vm.kill()
                    if line.startswith(b'QA exit ') and line!=OK:
                        raise RuntimeError(f'{logpath.name} {line!r}')
            rc=vm.wait(timeout=5)
            after=time.monotonic()
        except TimeoutError:
            print(json.dumps({'backend':backend,'guest_phase':phase,'timeout':budget,
                              'pressure_before':prev,'pressure_at_timeout':sample()}),flush=True)
            raise
        finally:
            if vm.poll() is None: vm.kill();vm.wait(timeout=5)
            vm.stdout.close()
    assert len([line for line in seen if line.startswith(b'QA raw carrier /dev/vda1: write back')])==1
    if phase=='probe':
        assert seen.count(b'QA archive checker ready') == 1
    if any(b'Kernel panic' in x or b'BUG:' in x for x in seen): raise RuntimeError(f'{logpath.name} kernel fault')
    if phase=='write':
        assert edge is not None and rc==-signal.SIGKILL and seen.count(CUT)==1 and OK not in seen
    else:
        assert rc==0 and seen.count(OK)==1 and b'QA runtime ready' in seen,(logpath,rc)
    results=[json.loads(line) for line in seen if line.startswith(b'{"phase": ')]
    inode_stats=[json.loads(line) for line in seen if line.startswith(b'{"stat_phase": ')]
    assert [row['stat_phase'] for row in inode_stats]=={'write':['before-sync'],'verify':['reopen-1','reopen-2'],'probe':[]}[phase]
    for row in inode_stats:
        assert row['checked']==counts and all(0 < n <= counts[k] for k,n in row['mismatch'].items())
        assert len(row['examples'])==min(6,sum(row['mismatch'].values()))
        for item in row['examples']:
            name,kind,want,observed=(item[k] for k in ('path','kind','expected','observed'))
            assert expected[name][0]==kind and kind in row['mismatch']
            assert len(want)==len(observed)==5 and want!=observed
    counters=[]
    if phase=='write':
        for name in (b'QA raw baseline: ',b'QA raw after extract: '):
            lines=[line.removeprefix(name) for line in seen if line.startswith(name)]
            assert len(lines)==1,lines
            stats=list(map(int,lines[0].split())); assert len(stats)>=17,stats
            counters.append(stats)
        # OpenZFS may defer ordinary extraction writes until the explicit syncs.
        assert all(counters[0][i]<=counters[1][i] for i in (6,15)),counters
        if backend=='tide':
            assert all(counters[0][i]<counters[1][i] for i in (6,15)),counters
        keys=['extract','fsync-files','fsync-directories']
        assert [x['phase'] for x in results]==keys and [x['result'] for x in results]==[0,len(files),counts['dir']+1]
        direct_owner = backend == 'tide'
        assert results[-1].get('owner_cut',False) is direct_owner
        assert seen.count(OWNER) == int(direct_owner)
        last_ack = next(i for i, line in enumerate(seen) if line.startswith(b'{"phase": "fsync-directories"'))
        mtime_idx=next(i for i,line in enumerate(seen) if line.startswith(b'{"stat_phase": '))
        files_ack=next(i for i,line in enumerate(seen) if line.startswith(b'{"phase": "fsync-files"'))
        assert mtime_idx < files_ack < last_ack < seen.index(CUT)
        if direct_owner:
            assert last_ack < seen.index(OWNER) < seen.index(CUT)
    if phase=='verify':
        assert [x['phase'] for x in results]==[f'{p}-{i}' for i in (1,2) for p in ('names','lstat','read')]
        assert [x['result'] for x in results]==[len(expected),len(expected),want_bytes]*2
    return {'backend':backend,'guest_phase':phase,'qemu_exit':rc,'seconds_from_serial_marker_to_wait':None if edge is None else round(after-edge,6),
            'guest_results':results,'archive_stat':inode_stats,'raw_extract_counters':counters,'pressure_before':prev,'pressure_after':sample()}

def fresh_image(disk):
    with disk.open('xb') as image:
        image.truncate(12 * GIB)
    sp.run(['/usr/sbin/sfdisk','--quiet','--no-reread','--no-tell-kernel',str(disk)],check=True,timeout=10,
           input=b'label: dos\nunit: sectors\n\nstart=2048, size=25161728, type=83\n')
    with disk.open('rb') as image:
        os.fsync(image.fileno())

def main():
    if not __debug__:
        raise SystemExit('archive validation requires Python assertions')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path, help='trusted Linux 7.0 tar or pinned prefix')
    parser.add_argument('cli', type=Path, help='installed Linux tidefsctl from the revision under test')
    parser.add_argument('scratch', type=Path, help='private directory outside the source checkout')
    parser.add_argument('--cli-sha256', required=True)
    parser.add_argument('--probe-only', action='store_true', help='boot both guests without mounting the archive')
    parser.add_argument('--correctness-only', action='store_true',
                        help='extend the 600-second tar cutoff to 1500 seconds')
    args = parser.parse_args()
    archive, cli, scratch = (p.resolve(strict=True) for p in (args.archive, args.cli, args.scratch))
    length = archive.stat().st_size
    if (not archive.is_file() or length not in INPUTS or not cli.is_file() or not scratch.is_dir()
            or scratch.stat().st_uid != os.getuid() or stat.S_IMODE(scratch.stat().st_mode) != 0o700
            or scratch.is_relative_to(REPO) or any(c in str(p) for p in (archive, scratch) for c in ',\n')):
        parser.error('need pinned archive, installed CLI, and an owned mode-0700 external scratch directory')
    if not os.access('/dev/kvm', os.R_OK | os.W_OK):
        parser.error('need read/write access to /dev/kvm')
    for executable in ('qemu-system-x86_64', 'readelf', 'sfdisk', 'zstd', 'cpio', 'gzip'):
        if not shutil.which(executable):
            parser.error(f'missing executable: {executable}')
    pins = INPUTS[length]
    require_room(scratch, length, args.probe_only)
    require_digest(archive, pins[0])
    require_digest(cli, args.cli_sha256)
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix='archive-stage.', dir=scratch) as staged:
        # Retain this run's consoles and any failed carrier. Do not retain
        # the boot image or grow a second member before the first is reaped.
        root = Path(tempfile.mkdtemp(prefix='archive-cut.', dir=scratch))
        unpack_budget = 1500 if args.correctness_only else 600
        expected, inode_digest = stage(Path(staged), cli, args.cli_sha256, archive, length, pins, unpack_budget)
        boot = Path(staged) / 'boot.cpio.gz'
        print(json.dumps(dict(output=str(root), cli_sha256=args.cli_sha256, archive_sha256=pins[0],
                              oracle_sha256=pins[1], inode_stat_sha256=inode_digest,
                              initramfs_sha256=digest(boot), tar_cutoff=unpack_budget,
                              correctness_only=args.correctness_only, probe_only=args.probe_only)), flush=True)
        failed = False
        for backend in ('zfs', 'tide'):
            require_room(scratch, length, args.probe_only)
            arm = root / backend
            arm.mkdir()
            disk = arm / 'carrier.img'
            fresh_image(disk)
            try:
                print(json.dumps(run_vm(boot, archive, expected, backend, 'probe', disk,
                                        arm / 'probe.console')), flush=True)
            finally:
                disk.unlink()
            if args.probe_only:
                continue
            fresh_image(disk)
            write = run_vm(boot, archive, expected, backend, 'write', disk, arm / 'write.console')
            print(json.dumps(write), flush=True)
            verify = run_vm(boot, archive, expected, backend, 'verify', disk, arm / 'verify.console')
            print(json.dumps(verify), flush=True)
            bad = sum(sum(row['mismatch'].values()) for row in write['archive_stat'] + verify['archive_stat'])
            print(json.dumps(dict(backend=backend, archive_stat_mismatches=bad,
                                  through_sync_seconds=round(sum(x['seconds'] for x in write['guest_results']), 6))),
                  flush=True)
            if bad:
                disk.chmod(0o400)
                failed = True
            else:
                disk.unlink()
    return 3 if failed else 0


if __name__ == '__main__':
    def cancel(signum, _frame):
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGTERM, cancel)
    raise SystemExit(main())
