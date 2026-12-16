import contextlib
import errno
import hashlib
import os
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


cli, scratch = map(Path, sys.argv[1:3])
mode, ratio = sys.argv[3:5]
count = int(ratio)
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
with tempfile.TemporaryDirectory(prefix='qagroup', dir=scratch) as root:
    root = Path(root)
    name = root.name
    member = root / 'member'
    with member.open('xb') as f:
        f.truncate(512 << 20)
    disk = sp.check_output(['losetup', '--find', '--show', member], text=True, timeout=10).strip()
    mnt = root / 'mnt'
    mnt.mkdir()
    owner = None
    fds = []
    env = dict(os.environ, TIDEFS_QA_GROUP_EVIDENCE=mode)

    def ctl(*args):
        return sp.run([cli, *args], env=env, capture_output=True, text=True, timeout=30)

    def mount(phase, readonly=False):
        global owner
        path = root / f'{phase}.log'
        with path.open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--devices', disk,
                              '--mountpoint', mnt, *(['--read-only'] if readonly else [])],
                             env=env, stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 20
        while time.monotonic() < until:
            assert owner.poll() is None, path.read_text()
            if os.path.ismount(mnt) and ctl('pool', 'status', name).returncode == 0:
                return path
            time.sleep(.025)
        raise AssertionError(path.read_text())

    def export():
        result = ctl('pool', 'export', name)
        assert result.returncode == 0 and owner.wait(timeout=20) == 0, result
        assert not os.path.ismount(mnt)

    try:
        for attempt in range(10):
            result = ctl('pool', 'create', '--no-mount', name, '--devices', disk)
            if result.returncode == 0:
                break
            assert attempt < 9 and 'is locked by another holder' in result.stderr, result
            time.sleep(.15)
        log = mount('live')
        for n in range(count):
            (mnt / f'f{n:04}').touch(exist_ok=False)
        directory = os.open(mnt, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        before = time.monotonic()
        expected = {}
        for n in range(count):
            name_part = f'f{n:04}'
            payload = hashlib.shake_256(name_part.encode()).digest(16384)
            fd = os.open(mnt / name_part, os.O_RDWR)
            fds.append(fd)
            assert os.write(fd, payload) == len(payload)
            expected[name_part] = payload
        began = time.monotonic()
        os.fsync(fds[0])
        ended = time.monotonic()
        print(mode, count, 'write_s', began-before, 'first_file_sync_s', ended-began, flush=True)
        for l in log.read_text().splitlines():
            if l.startswith('QA '):
                print(l)
        owner.kill()
        assert owner.wait(timeout=15) == -9
        while fds:
            try:
                os.close(fds.pop())
            except OSError as exc:
                assert exc.errno == errno.ENOTCONN, exc
        if sp.run(['findmnt','-n','--mountpoint',mnt],capture_output=True,timeout=10).returncode == 0:
            sp.run(['umount', mnt], check=True, timeout=10)
        mount('reopen', readonly=True)
        assert {file.name for file in mnt.iterdir()} == set(expected)
        for file, payload in expected.items():
            assert (mnt / file).read_bytes() == payload
        export()
        print('GROUP EXACT', flush=True)
    finally:
        while fds:
            with contextlib.suppress(OSError):
                os.close(fds.pop())
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)
        if sp.run(['findmnt','-n','--mountpoint',mnt],capture_output=True,timeout=10).returncode == 0:
            sp.run(['umount', mnt], check=True, timeout=10)
        sp.run(['losetup', '-d', disk], check=True, timeout=10)
