import contextlib
import hashlib
import json
import os
import statistics
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


bins, scratch = map(Path, sys.argv[1:3])
arm, waves, width = sys.argv[3], *map(int, sys.argv[4:6])
assert arm in ('control', 'candidate') and 1 <= waves <= 64 and 2 <= width <= 64
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
size = 16384
zfs = arm == 'zfs'


def command(*args):
    p = sp.run(args, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, (args, p.stderr, p.stdout)
    return p.stdout.strip()


def sync_directory(path):
    fd = os.open(path, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


with tempfile.TemporaryDirectory(prefix='qasg', dir=scratch) as root:
    root = Path(root)
    name = root.name
    member = root / 'member'
    with member.open('xb') as f:
        f.truncate(512 << 20)
    disk = command('losetup', '--find', '--show', member)
    st = Path(disk).stat()
    mnt = root / 'mnt'
    mnt.mkdir()
    owner = None
    zfs_imported = False
    fds = []

    def ctl(*args):
        return command(bins / 'quote-cli', *args)

    def mount_tidefs(phase, readonly=False):
        global owner
        logname = root / f'{phase}.log'
        with logname.open('xb') as log:
            owner = sp.Popen([bins / 'quote-cli', 'pool', 'import', name, '--foreground', '--devices', disk,
                              '--mountpoint', mnt, '-o', 'noatime', *(['--read-only'] if readonly else [])],
                             stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 20
        while time.monotonic() < until:
            assert owner.poll() is None, logname.read_text()
            if os.path.ismount(mnt):
                ctl('pool', 'status', name)
                return
            time.sleep(.025)
        raise AssertionError(logname.read_text())

    def export():
        global zfs_imported
        if zfs:
            command('zpool', 'export', name)
            zfs_imported = False
        else:
            ctl('pool', 'export', name)
            assert owner.wait(timeout=20) == 0
        assert not os.path.ismount(mnt)

    try:
        if zfs:
            command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', mnt,
                    '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off',
                    '-O', 'dedup=off', '-O', 'recordsize=128K', '-O', 'sync=standard', name, disk)
            zfs_imported = True
            props = dict(line.split('\t') for line in command('zfs', 'get', '-Hp', '-o', 'property,value',
                'atime,checksum,compression,dedup,recordsize,sync', name).splitlines())
            assert props == dict(atime='off', checksum='blake3', compression='off', dedup='off',
                                 recordsize='131072', sync='standard'), props
        else:
            for attempt in range(10):
                p = sp.run([bins / 'quote-cli', 'pool', 'create', '--no-mount', name, '--devices', disk],
                           capture_output=True, text=True, timeout=30)
                if p.returncode == 0:
                    break
                assert attempt < 9 and 'is locked by another holder' in p.stderr, p.stderr
                time.sleep(.15)
            mount_tidefs('live')
        assert command('findmnt', '-nr', '-M', mnt, '-o', 'FSTYPE') == ('zfs' if zfs else 'fuse')
        expected = {}
        for n in range(waves * width):
            filename = f'f{n:04}'
            (mnt / filename).touch(exist_ok=False)
            expected[filename] = hashlib.shake_256(filename.encode()).digest(size)
        sync_directory(mnt)
        batches = [list(expected)[i:i+width] for i in range(0, len(expected), width)]
        first = []
        phase = time.monotonic()
        probes = []
        owner_log = root / 'live.log'
        for batch in batches:
            for filename in batch:
                fd = os.open(mnt / filename, os.O_RDWR)
                fds.append(fd)
                assert os.write(fd, expected[filename]) == size
            offset = owner_log.stat().st_size
            begin = time.monotonic()
            os.fsync(fds[0])
            first.append(time.monotonic() - begin)
            with owner_log.open('r') as f:
                f.seek(offset)
                lines = list(f)
                probes.append(dict(marks=[line.split()[2:] for line in lines if line.startswith('QA ordered-sync ')],
                                   gate=[dict(item.split('=', 1) for item in line.split()[2:])
                                         for line in lines if line.startswith('QA checkpoint-gate ')]))
            for fd in fds[1:]:
                os.fsync(fd)
            while fds:
                os.close(fds.pop())
        sync_directory(mnt)
        elapsed = time.monotonic() - phase
        phase = time.monotonic()
        export()
        export_secs = time.monotonic() - phase
        if zfs:
            command('zpool', 'import', '-d', disk, '-o', 'readonly=on', '-o', 'cachefile=none', name)
            zfs_imported = True
            assert command('zpool', 'get', '-H', '-o', 'value', 'readonly', name) == 'on'
        else:
            mount_tidefs('reopen', readonly=True)
        assert {file.name for file in mnt.iterdir()} == set(expected)
        for filename, payload in expected.items():
            assert (mnt / filename).read_bytes() == payload, filename
        export()
        for i, marks in enumerate(probes):
            print('wave', json.dumps(dict(index=i, wall_s=first[i], **marks)))
        print(json.dumps(dict(arm=arm, waves=waves, width=width, bytes=len(expected)*size,
                              elapsed=elapsed, first_sync_median_s=statistics.median(first),
                              first_sync_max_s=max(first), export_s=export_secs, exact=True)), flush=True)
    finally:
        while fds:
            with contextlib.suppress(OSError):
                os.close(fds.pop())
        if zfs_imported:
            command('zpool', 'export', name)
        elif owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)
        if sp.run(['findmnt', '-n', '--mountpoint', mnt], capture_output=True, timeout=10).returncode == 0:
            command('umount', mnt)
        assert Path(disk).stat().st_rdev == st.st_rdev
        command('losetup', '-d', disk)
