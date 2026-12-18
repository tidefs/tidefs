# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One client, one fresh file member, identical acknowledged overwrites."""
import hashlib
import json
import os
import secrets
import signal
import statistics
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


area = Path(sys.argv[1]).resolve(strict=True)
assert sys.argv[2:] == ['--mode', 'smoke']
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['stat','-f','-c','%T','/run']).strip() == b'tmpfs'
assert Path('/run').stat().st_dev == Path('/run/tidefs').stat().st_dev
assert sp.check_output(['zpool','list','-Ho','name']).strip() == b''
cli = area/'trial'
provider_dir = area/'service-directory'
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37'*32, LC_ALL='C')
ops = 24
chunk = 128 << 10
payloads = [hashlib.shake_256(f'overwrite-{i}'.encode()).digest(chunk) for i in range(ops+1)]
guard = b'independent guard for matched write timing\n'


def command(*args, changes=None):
    p = sp.run(args, timeout=40, env=env | (changes or {}), capture_output=True)
    if p.returncode:
        raise ValueError(f'{args}: {p.returncode}: {(p.stderr+p.stdout).decode(errors="replace")}')
    return p.stdout


def mounted(path):
    return sp.run(['findmnt','-rn','-M',path], timeout=3, capture_output=True).returncode == 0


def steals():
    return tuple(map(int, Path('/proc/stat').read_text().splitlines()[0].split()[1:9]))


def persist(path, value):
    with path.open('xb', buffering=0) as f:
        assert f.write(value) == len(value)
        os.fsync(f.fileno())


def arm(kind, rotate):
    root = Path(tempfile.mkdtemp(prefix=kind+'-', dir=area))
    member, mount, log = (root/p for p in ('member','mount','owner.log'))
    mount.mkdir()
    name = 'qafnt' + secrets.token_hex(5)
    # Preallocate the same extent size, without provisioning or attaching a device.
    with member.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 64 << 20)
    owner = None
    zfs_created = False
    zfs_guid = None
    def prove_zfs():
        assert command('zpool','list','-Ho','name').splitlines() == [name.encode()]
        assert str(member).encode() in command('zpool','status','-P',name)
        nonlocal zfs_guid
        guid = command('zpool','get','-Hp','-o','value','guid',name).strip()
        assert guid and (zfs_guid is None or guid == zfs_guid)
        zfs_guid = guid
    def open_tidefs(readonly):
        nonlocal owner
        with log.open('ab') as out:
            owner = sp.Popen([cli,'pool','import',name,'--foreground','--exit-on-unmount',
                '--mountpoint',mount,'--coherency','strict','--options','noatime',
                *(['--read-only'] if readonly else []),'--devices',member],
                env=env | ({'TIDEFS_QA_HOST_WRITE_BATCH': str(provider_dir)} if kind == 'hosted' and not readonly else {}),
                stdout=out, stderr=sp.STDOUT, stdin=sp.DEVNULL)
        until = time.monotonic() + 30
        while not mounted(mount):
            assert owner.poll() is None and time.monotonic() < until, log.read_text()
            time.sleep(.005)
        assert not readonly or b'ro' in command('findmnt','-rn','-M',mount,'-o','OPTIONS').strip().split(b',')
    def export():
        nonlocal owner
        if kind == 'zfs':
            prove_zfs()
            command('zpool','export',name)
        else:
            command(cli,'pool','export',name,'--devices',member)
            assert owner.wait(timeout=15) == 0, log.read_text()
            owner = None
        assert not mounted(mount)
    try:
        if kind == 'zfs':
            command('zpool','create','-o','ashift=12','-o','cachefile=none','-m',mount,
                '-O','atime=off','-O','compression=off','-O','checksum=blake3',
                '-O','recordsize=128K','-O','sync=standard','-O','primarycache=all',name,member)
            zfs_created = True
            prove_zfs()
            props = command('zfs','get','-Hp','-o','property,value',
                'atime,compression,checksum,recordsize,sync,primarycache',name).decode().splitlines()
            assert dict(row.split('\t') for row in props) == dict(atime='off',compression='off',checksum='blake3',recordsize='131072',sync='standard',primarycache='all'), props
        else:
            command(cli,'pool','create',name,'--file-devices','--no-mount','--zero','--devices',member)
            with member.open('rb', buffering=0) as f:
                assert os.pread(f.fileno(),8,270336) == b'TFSBLK2\0'
            open_tidefs(False)
        persist(mount/'guard', guard)
        persist(mount/'payload', payloads[0])
        before = steals()
        rounds=[]
        elapsed_start=time.monotonic_ns()
        fd=os.open(mount/'payload', os.O_WRONLY)
        try:
            for value in payloads[1:]:
                a=time.monotonic_ns()
                assert os.pwrite(fd,value,0)==len(value)
                b=time.monotonic_ns()
                os.fsync(fd)
                c=time.monotonic_ns()
                rounds.append(((b-a)/1e6,(c-b)/1e6))
        finally:
            os.close(fd)
        elapsed=(time.monotonic_ns()-elapsed_start)/1e6
        after=steals()
        assert (mount/'payload').read_bytes() == payloads[-1]
        begin=time.monotonic_ns()
        export()
        export_ms=(time.monotonic_ns()-begin)/1e6
        begin=time.monotonic_ns()
        if kind == 'zfs':
            command('zpool','import','-d',member,'-o','cachefile=none','-o','readonly=on',zfs_guid.decode())
            prove_zfs()
            assert command('zpool','get','-Ho','value','readonly',name).strip()==b'on'
        else:
            open_tidefs(True)
        reopen=(time.monotonic_ns()-begin)/1e6
        assert (mount/'payload').read_bytes() == payloads[-1] and (mount/'guard').read_bytes() == guard
        export()
        span = None
        if kind != 'zfs':
            with member.open('rb',buffering=0) as f:
                a,b=(os.pread(f.fileno(),88,off) for off in (274432,278528))
                assert a==b
                span=int.from_bytes(a[8:16],'little')
                assert span==1,span
        ticks=[y-x for x,y in zip(before,after)]
        fsync=sorted(t[1] for t in rounds)
        print(json.dumps(dict(rotate=rotate,kind=kind,ns='private',ops=ops,ack_bytes=ops*chunk,
            elapsed_ms=elapsed, pwrite_median_ms=statistics.median(t[0] for t in rounds),
            fsync_median_ms=statistics.median(fsync), fsync_p95_ms=fsync[22], export_ms=export_ms,
            reopen_ms=reopen, steal_pct=100*ticks[-1]/sum(ticks),span=span, rounds=rounds)),flush=True)
    finally:
        if kind == 'zfs' and zfs_created:
            if not command('zpool','list','-Ho','name').strip():
                command('zpool','import','-N','-d',member,'-o','cachefile=none',zfs_guid.decode())
            prove_zfs()
            command('zpool','destroy',name)
            assert not command('zpool','list','-Ho','name').strip()
        if owner is not None:
            if owner.poll() is None:
                owner.send_signal(signal.SIGKILL)
                owner.wait(timeout=15)
            if mounted(mount):
                command('umount','-l',mount)


provider_dir.mkdir(mode=0o700)
with (area/'service.log').open('xb') as log:
    provider = sp.Popen([area/'service', provider_dir, '2'], env=env,
                        stdout=log, stderr=sp.STDOUT, stdin=sp.DEVNULL)
try:
    end = time.monotonic() + 10
    while not (provider_dir/'write').is_socket():
        assert provider.poll() is None and time.monotonic() < end
        time.sleep(0.01)
    versions = {'kernel': os.uname().release, 'zfs': command('zfs','version').decode().splitlines()}
    print(json.dumps(versions),flush=True)
    for rotate, order in enumerate([('zfs','legacy','hosted'),('legacy','hosted','zfs'),('hosted','zfs','legacy')]):
        for kind in order:
            arm(kind, rotate)
finally:
    if provider.poll() is None:
        provider.kill()
        provider.wait(timeout=10)
