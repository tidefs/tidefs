import errno
import hashlib
import os
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


if not __debug__ or len(sys.argv) != 3:
    sys.exit('usage: python3 -I run.py INSTALLED_TIDEFSCTL SCRATCH (without -O)')
cli = Path(sys.argv[1]).resolve(strict=True)
if not cli.is_file() or not os.access(cli, os.X_OK):
    sys.exit(f'not an executable: {cli}')
case = Path(tempfile.mkdtemp(prefix='eof-', dir=sys.argv[2]))
mount = case / 'mnt'
mount.mkdir()
member = case / 'member.img'
with member.open('xb') as f:
    f.truncate(256 << 20)
name = 's4eof' + case.name.removeprefix('eof-')
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
owner = None


def ctl(*args):
    p = sp.run([cli, *args], env=env, capture_output=True, timeout=40)
    if p.returncode:
        raise RuntimeError((args, p.returncode, p.stdout, p.stderr))


def mount_pool(phase, mode):
    global owner
    log = case / (phase + '.log')
    with log.open('xb') as out:
        owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                          '--mountpoint', mount, *mode, '--devices', member],
                         stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=env)
    end = time.monotonic() + 20
    while not os.path.ismount(mount) and owner.poll() is None and time.monotonic() < end:
        time.sleep(0.03)
    assert owner.poll() is None and os.path.ismount(mount), log.read_text()
    fs, options = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'FSTYPE,OPTIONS'],
                                  text=True, timeout=5).split()
    assert fs == 'fuse' and ('ro' if mode else 'rw') in options.split(',')
    # The public lifecycle tests wait for the registered admin owner, which
    # starts after FUSE init. Require both that and a kernel lookup reply.
    end = time.monotonic() + 8
    while True:
        status = sp.run([cli, 'pool', 'status', name], env=env, capture_output=True,
                        timeout=5)
        assert owner.poll() is None, (phase, owner.returncode, log.read_text())
        if status.returncode != 0:
            assert time.monotonic() < end, (status.stderr, log.read_text())
            time.sleep(0.03)
            continue
        try:
            os.stat(mount / '.tidefs-readiness-miss')
        except FileNotFoundError:
            break
        except OSError as e:
            if e.errno != errno.ENOTCONN or time.monotonic() >= end:
                raise
            time.sleep(0.03)
        else:
            raise AssertionError('readiness sentinel unexpectedly exists')


def sync_dir():
    fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


print('fixture:', case, flush=True)
path = mount / 'payload'
base = bytes([0x5a]) * 16384
expected = base[:1024] + b'kept' + base[1028:4096]
try:
    ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
    mount_pool('live', [])
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
    owner_cut = False
    try:
        assert os.write(fd, base) == len(base)
        os.fsync(fd)
        sync_dir()
        assert os.pwrite(fd, b'discarded', 8192) == 9
        os.ftruncate(fd, 4096)
        assert os.fstat(fd).st_size == 4096
        assert os.pread(fd, 8192, 0) == base[:4096]
        phase = 'in-range pwrite'
        try:
            assert os.pwrite(fd, b'kept', 1024) == 4
            phase = 'file fsync'
            os.fsync(fd)
            phase = 'directory fsync'
            sync_dir()
        except OSError as e:
            if e.errno != errno.EIO:
                raise
            live = os.pread(fd, 8192, 0)
            wanted = base[:4096] if phase == 'in-range pwrite' else expected
            assert live == wanted, ('failed phase changed the file', phase, len(live))
            print(f'FUSE-TRUNCATE-EIO phase={phase}; live-length={len(live)}', flush=True)
            sys.exit(42)
        assert os.fstat(fd).st_size == 4096
        assert os.pread(fd, 8192, 0) == expected
        print('live bytes and both syncs verified', flush=True)
        owner.kill()
        assert owner.wait(timeout=12) == -signal.SIGKILL
        owner_cut = True
        print('verified owner SIGKILL before descriptor close', flush=True)
    finally:
        try:
            os.close(fd)
        except OSError as e:
            if not (owner_cut and e.errno == errno.ENOTCONN):
                raise
    owner = None
    sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
    mount_pool('cold', ['--read-only'])
    actual = path.read_bytes()
    assert actual == expected, (len(actual), hashlib.sha256(actual).hexdigest())
    ctl('pool', 'export', name)
    assert owner.wait(timeout=12) == 0 and not os.path.ismount(mount)
    owner = None
    print('FUSE-TRUNCATE-ACK-RECOVERY-PASS', flush=True)
finally:
    if sys.exc_info()[0] is not None and owner is not None:
        print('owner before cleanup:', owner.pid, owner.poll(), flush=True)
        for log in sorted(case.glob('*.log')):
            print(log.name, log.read_text()[-4096:], flush=True)
    if owner is not None and owner.poll() is None:
        owner.kill()
        owner.wait(timeout=12)
    if os.path.ismount(mount):
        sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
    assert not os.path.ismount(mount)
