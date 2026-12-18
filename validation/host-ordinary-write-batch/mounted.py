# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import errno
import fcntl
import json
import mmap
from concurrent.futures import ThreadPoolExecutor
import os
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


scratch = Path(sys.argv[1]).resolve(strict=True)
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['stat', '-f', '-c', '%T', '/run']).strip() == b'tmpfs'
assert Path('/run').stat().st_dev == Path('/run/tidefs').stat().st_dev
assert sys.argv[2] == '--mode' and sys.argv[3] in ('smoke', 'one', 'two', 'same', 'queued', 'short', 'lost', 'dependency', 'dependency-stock', 'native-order', 'native-loss', 'native-interrupt', 'native-read', 'native-read-loss', 'native-read-timeout', 'native-body', 'native-body-one', 'native-body-loss',
    'native-cross-read-one', 'native-cross-read-two', 'native-cross-write-one', 'native-cross-write-two', 'native-ordinary-read',
    'native-ordinary-read-control', 'native-ordinary-read-loss', 'native-ordinary-read-timeout',
    'native-ordinary-read-pair-one', 'native-ordinary-read-pair-two', 'native-ordinary-read-pair-fifo',
    'native-ordinary-read-pair-timeout', 'native-ordinary-read-pair-off')
mode = sys.argv[3]
cli = scratch / 'trial'
case = Path(tempfile.mkdtemp(prefix='host-batch-', dir=scratch))
provider_dir, arm, trace = (case / name for name in ('provider', 'arm', 'trace'))
provider_dir.mkdir(mode=0o700)
env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
ordinary_read = mode.startswith('native-ordinary-read')
read_pair = mode.startswith('native-ordinary-read-pair-')
cross_read = mode.startswith('native-cross-read')
cross_write = mode.startswith('native-cross-write')
peer_arm = case / 'peer-arm'
reader_threads = 2 if mode == 'native-cross-read-two' or (read_pair and not mode.endswith('-one')) else 1
workers = 2 if cross_read or mode == 'native-cross-write-two' or mode in ('two', 'same', 'native-body', 'native-body-loss') else 1
seed = bytes(range(251)) * 522 + b'a' * 50
replacement = seed.translate(bytes(range(255, -1, -1)))
assert len(seed) == 131072
assert len(replacement) == len(seed)
peers = []
provider = None
read_provider = None
read_trace = case / "read-trace"
read_arm = case / "read-arm"


def wait_for(test, label, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        found = test()
        if found:
            return found
        time.sleep(0.02)
    raise AssertionError(label)


def kill(proc):
    if proc is not None and proc.poll() is None:
        proc.send_signal(signal.SIGKILL)
        proc.wait(timeout=10)


def trace_lines():
    return trace.read_text().splitlines() if trace.is_file() else []


def slots(image):
    with image.open('rb', buffering=0) as f:
        return tuple(os.pread(f.fileno(), 216, offset) for offset in (282624, 286720, 290816))


class Pool:
    def __init__(self, index):
        self.name = 'qahwb' + secrets.token_hex(5)
        self.root = case / str(index)
        self.root.mkdir()
        self.image = self.root / 'member'
        self.mount = self.root / 'mount'
        self.mount.mkdir()
        self.owner = None
        self.expected = seed.translate(bytes(x ^ 0x37 for x in range(256))) if read_pair else seed
        self.other_expected = seed if index == 0 else bytes(byte ^ 0x7f for byte in seed)
        self.guard = (self.name + ' guard').encode()
        with self.image.open('xb') as f:
            f.truncate(64 << 20)
        sp.run([cli, 'pool', 'create', self.name, '--file-devices', '--no-mount', '--zero', '--devices', self.image],
               env=env, check=True, timeout=30, stdout=sp.DEVNULL)

    def start(self, label, hosted=False, readonly=False):
        assert self.owner is None
        flags = ['--read-only'] if readonly else []
        self.log = self.root / (label + '.log')
        mode_env = {'TIDEFS_QA_HOST_WRITE_BATCH': str(provider_dir), 'TIDEFS_QA_HOST_WRITE_TRACE':'1'} if hosted else {}
        if hosted and (cross_read or ordinary_read or mode.startswith('native-read')):
            mode_env['TIDEFS_QA_HOSTED_READ'] = str(provider_dir)
        if hosted and ordinary_read and mode != 'native-ordinary-read-control':
            mode_env['TIDEFS_QA_NATIVE_ORDINARY_READ'] = '1'
        if hosted and read_pair:
            mode_env['TIDEFS_QA_NATIVE_ATTRIBUTION'] = '1'
            if not mode.endswith('-off'):
                mode_env['TIDEFS_QA_NATIVE_ORDINARY_READ_PAIR'] = '1'
        if hosted and mode.startswith('native-body'):
            mode_env['TIDEFS_QA_NATIVE_SUCCESSOR_BODY'] = '1'
        if hosted and mode.startswith('native-'):
            mode_env['TIDEFS_QA_NATIVE_CONTENT_FSYNC'] = '1'
        with self.log.open('xb') as out:
            self.owner = sp.Popen([cli, 'pool', 'import', self.name, '--foreground', '--exit-on-unmount',
                                   '--mountpoint', self.mount, '--coherency', 'strict', '--options', 'noatime', *flags, '--devices', self.image],
                                  env=env | mode_env, stdout=out, stderr=sp.STDOUT, stdin=sp.DEVNULL)
        def ready():
            assert self.owner.poll() is None, (label, self.log.read_text())
            return os.path.ismount(self.mount)
        wait_for(ready, 'mount ' + label)

    def stop(self):
        kill(self.owner)
        self.owner = None
        if sp.run(['findmnt', '-rn', '-M', self.mount], stdout=sp.DEVNULL, timeout=5).returncode == 0:
            sp.run(['umount', '-l', self.mount], check=True, timeout=10)

    def init(self):
        self.start('seed')
        for name, data in [('data', self.expected), ('other', self.other_expected), ('guard', self.guard)]:
            with (self.mount / name).open('wb', buffering=0) as out:
                assert out.write(data) == len(data)
                os.fsync(out.fileno())
        # Unmount and let the exact owner export its labels normally.
        sp.run(['umount', self.mount], check=True, timeout=15)
        assert self.owner.wait(timeout=25) == 0, self.log.read_text()
        self.owner = None
        if mode.startswith('native-body'):
            sp.run([cli, 'pool', 'set', self.name, 'compression.algorithm=zstd', '--devices', self.image],
                   check=True, env=env, timeout=30)
        self.start('live', hosted=mode != 'dependency-stock')
        assert (self.mount / 'data').read_bytes() == self.expected

    def overwrite(self, payload, name='data'):
        assert name in ('data', 'other')
        try:
            with (self.mount / name).open('r+b', buffering=0) as io:
                assert os.pwrite(io.fileno(), payload, 0) == len(payload)
                os.fsync(io.fileno())
            if name == 'data':
                self.expected = payload
            else:
                self.other_expected = payload
            return 0
        except OSError as error:
            return error.errno

    def submissions(self):
        return self.log.read_bytes().count(b'qa-host-write-submitted ')

    def verify_cold(self):
        self.stop()
        self.start('cold', readonly=True)
        assert (self.mount / 'data').read_bytes() == self.expected
        assert (self.mount / 'other').read_bytes() == self.other_expected
        assert (self.mount / 'guard').read_bytes() == self.guard


def setup_provider(a, b):
    assert provider is None
    kwargs = {'LD_PRELOAD': str(scratch / 'hold.so'), 'QA_HELD_MEMBER': str(a.image),
              'QA_ARM': str(arm), 'QA_PROVIDER_TRACE': str(trace)}
    if cross_read:
        kwargs.update(QA_PEER_MEMBER=str(b.image), QA_PEER_ARM=str(peer_arm))
    if mode.startswith('native-body'):
        kwargs['TIDEFS_QA_HOST_WRITE_TRACE'] = '1'
    if mode == 'short':
        kwargs['QA_SHORT'] = '1'
    with (case / 'provider.log').open('xb') as out:
        process = sp.Popen([scratch / 'service', provider_dir, str(workers)], env=env | kwargs,
                           stdout=out, stderr=sp.STDOUT, stdin=sp.DEVNULL)
    return process


try:
    a = Pool(0)
    peers.append(a)
    b = Pool(1) if cross_read or cross_write or mode in ('one', 'two', 'queued') else None
    if b is not None:
        peers.append(b)
    provider = setup_provider(a, b)
    wait_for(lambda: (provider_dir / 'write').is_socket(), 'provider socket')
    if cross_read or ordinary_read or mode.startswith('native-read'):
        trace_env = {'LD_PRELOAD': str(scratch / 'hold.so'), 'QA_HELD_MEMBER': str(a.image),
                     'QA_READ_TRACE': str(read_trace)}
        if cross_read:
            trace_env['QA_PEER_MEMBER'] = str(b.image)
        if cross_read or ordinary_read or mode in ('native-read-loss', 'native-read-timeout'):
            read_arm.touch(exist_ok=False)
            trace_env['QA_READ_ARM'] = str(read_arm)
        with (case / 'reader.log').open('xb') as out:
            read_provider = sp.Popen([scratch / 'reader', provider_dir, str(reader_threads)], env=env | trace_env,
                                     stdout=out, stderr=sp.STDOUT, stdin=sp.DEVNULL)
        wait_for(lambda: (provider_dir / 'read').is_socket(), 'shared READ socket')
    a.init()
    if b is not None:
        b.init()
        assert len({a.owner.pid, b.owner.pid, provider.pid}) == 3
        if cross_read:
            assert read_provider.pid not in {a.owner.pid, b.owner.pid, provider.pid}
    old = slots(a.image)
    a_submitted = a.submissions()
    old_count = len(trace_lines())
    if read_pair:
        fds = [os.open(a.mount / name, os.O_RDONLY | os.O_DIRECT) for name in ('other', 'data')]
        writer = os.open(a.mount / 'other', os.O_RDWR)

        def direct(which):
            with mmap.mmap(-1, 65536) as buffer:
                assert os.preadv(fds[which], [buffer], 4096) == len(buffer)
                return buffer[:]

        def overwrite():
            try:
                assert os.pwrite(writer, replacement, 0) == len(replacement)
                os.fsync(writer)
                a.other_expected = replacement
                return 0
            except OSError as error:
                return error.errno

        def read_rows():
            return [line.split() for line in read_trace.read_text().splitlines()]

        def decision(reason):
            return f'qa-native-read-decision {reason}' in a.log.read_text()

        def release():
            read_arm.with_suffix('.release').touch(exist_ok=True)

        failed = mode.endswith('-timeout')
        expected = [data[4096:4096 + 65536] for data in (a.other_expected, a.expected)]
        try:
            with ThreadPoolExecutor(max_workers=4) as jobs:
                try:
                    first = jobs.submit(direct, 0)
                    wait_for(read_arm.with_suffix('.entered').exists, 'first ordinary READ in actual member pread', timeout=1.5)
                    assert not first.done() and len(read_rows()) == 1 and a.submissions() == a_submitted
                    older = None
                    if mode.endswith('-fifo'):
                        older = jobs.submit(direct, 0)
                        wait_for(lambda: decision('same-inode-as-read'), 'older same-inode request deferred', timeout=.5)
                    peer = jobs.submit(direct, 1)
                    if mode.endswith(('-two', '-timeout')):
                        assert peer.result(timeout=1) == expected[1]
                        assert decision('posted') and not first.done()
                        assert len({row[1] for row in read_rows()}) == 2 and len(read_rows()) == 5
                        assert a.submissions() == a_submitted and slots(a.image) == old
                        print(mode, 'disjoint READ finished using a second TID on the same host service', flush=True)
                    else:
                        if mode.endswith('-one'):
                            wait_for(lambda: decision('posted'), 'disjoint ordinary READ posted', timeout=.5)
                        elif mode.endswith('-off'):
                            wait_for(lambda: decision('no-parked-write'), 'switch-off receiver refused overlap', timeout=.5)
                        time.sleep(.15)
                        assert not first.done() and not peer.done() and len(read_rows()) == 1
                        if older is not None:
                            assert not older.done() and not decision('posted')
                        print(mode, 'disjoint READ did not finish during hold', flush=True)
                    if failed:
                        later = jobs.submit(overwrite)
                        try:
                            first.result(timeout=4)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        else:
                            raise AssertionError('timed-out ordinary READ returned bytes')
                        assert later.result(timeout=5) == errno.EIO and slots(a.image) == old
                        uuid, = [line.split()[-1] for line in a.log.read_text().splitlines() if 'pool uuid:' in line]
                        with (Path('/run/tidefs/import') / uuid).open('rb') as claim:
                            kill(a.owner)
                            try:
                                fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            except BlockingIOError:
                                pass
                            else:
                                raise AssertionError('timed-out first READ lost import custody after peer success')
                            kill(read_provider)
                            fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    else:
                        release()
                        assert first.result(timeout=4) == expected[0]
                        if older is not None:
                            assert older.result(timeout=4) == expected[0]
                        assert peer.result(timeout=4) == expected[1]
                        assert slots(a.image) == old
                        assert overwrite() == 0
                        result = json.loads(sp.check_output([cli, 'pool', 'scrub', a.name, '--json'], env=env, timeout=30))
                        assert result['pass'] and result['blocks_clean'] == 6, result
                finally:
                    release()
        finally:
            for fd in [*fds, writer]:
                try:
                    os.close(fd)
                except OSError as error:
                    if not failed or error.errno not in (errno.EIO, errno.ENOTCONN):
                        raise
        if not failed:
            sp.run(['umount', a.mount], check=True, timeout=15)
            assert a.owner.wait(timeout=25) == 0, a.log.read_text()
        a.verify_cold()
        print(mode, 'exact cold file, peer and guard', flush=True)
        sys.exit(0)
    if ordinary_read:
        rd = os.open(a.mount / 'other', os.O_RDONLY | os.O_DIRECT)
        wr = os.open(a.mount / 'other', os.O_RDWR)

        def direct():
            with mmap.mmap(-1, 65536) as buffer:
                assert os.preadv(rd, [buffer], 4096) == len(buffer)
                return buffer[:]

        def write_same():
            try:
                assert os.pwrite(wr, replacement, 0) == len(replacement)
                os.fsync(wr)
                a.other_expected = replacement
                return 0
            except OSError as error:
                return error.errno

        try:
            # A buffered read does not borrow the physical host READ service.
            assert (a.mount / 'other').read_bytes() == seed
            assert not read_trace.exists()
            with ThreadPoolExecutor(max_workers=2) as jobs:
                try:
                    read = jobs.submit(direct)
                    if mode == 'native-ordinary-read-control':
                        assert read.result(timeout=3) == seed[4096:4096 + 65536]
                        assert not read_trace.exists()
                    else:
                        wait_for(read_arm.with_suffix('.entered').exists, 'ordinary READ held on worker', timeout=1.5)
                        assert not read.done() and a.submissions() == a_submitted
                        later = jobs.submit(write_same)
                        time.sleep(.15)
                        assert not later.done() and slots(a.image) == old and a.submissions() == a_submitted
                        if mode == 'native-ordinary-read-loss':
                            kill(read_provider)
                        elif mode == 'native-ordinary-read':
                            read_arm.with_suffix('.release').touch()
                        if mode in ('native-ordinary-read-loss', 'native-ordinary-read-timeout'):
                            try:
                                read.result(timeout=5)
                            except OSError as error:
                                assert error.errno == errno.EIO, error
                            else:
                                raise AssertionError('unconfirmed hosted read returned bytes')
                            if mode == 'native-ordinary-read-timeout':
                                assert later.result(timeout=8) == errno.EIO and slots(a.image) == old
                                uuid, = [line.split()[-1] for line in a.log.read_text().splitlines() if 'pool uuid:' in line]
                                with (Path('/run/tidefs/import') / uuid).open('rb') as claim:
                                    kill(a.owner)
                                    try:
                                        fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                                    except BlockingIOError:
                                        pass
                                    else:
                                        raise AssertionError('timed-out ordinary READ lost import custody')
                                    kill(read_provider)
                                    fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            else:
                                assert later.result(timeout=15) == 0
                                assert direct() == replacement[4096:4096 + 65536]
                        else:
                            assert read.result(timeout=4) == seed[4096:4096 + 65536]
                            assert read_trace.read_text().count('read ') == 4
                            assert later.result(timeout=15) == 0
                            assert direct() == replacement[4096:4096 + 65536]
                            result = json.loads(sp.check_output([cli, 'pool', 'scrub', a.name, '--json'], env=env, timeout=30))
                            assert result['pass'] and result['blocks_clean'] > 0, result
                            print(mode, 'clean blocks:', result['blocks_clean'], flush=True)
                finally:
                    read_arm.with_suffix('.release').touch(exist_ok=True)
        finally:
            for fd in (rd, wr):
                try:
                    os.close(fd)
                except OSError as error:
                    if mode != 'native-ordinary-read-timeout' or error.errno not in (errno.EIO, errno.ENOTCONN):
                        raise
        if mode != 'native-ordinary-read-timeout':
            sp.run(['umount', a.mount], check=True, timeout=15)
            assert a.owner.wait(timeout=25) == 0, a.log.read_text()
        a.verify_cold()
        print(mode, 'exact cold file, peer and guard', flush=True)
        sys.exit(0)
    if mode not in ('smoke', 'dependency-stock'):
        arm.touch(exist_ok=False)
    if cross_read or cross_write:
        previous_b = slots(b.image)
        b_submitted = b.submissions()
        newer_b = bytes(x ^ 0x53 for x in seed)

        def direct(fd):
            with mmap.mmap(-1, 65536) as buffer:
                assert os.preadv(fd, [buffer], 4096) == 65536
                return buffer[:]

        def read_rows():
            return [line.split() for line in read_trace.read_text().splitlines()] if read_trace.exists() else []

        def release(gate):
            gate.with_suffix('.release').touch(exist_ok=True)

        with ThreadPoolExecutor(max_workers=4) as jobs:
            fds = []
            try:
                if cross_read:
                    fds = [os.open(pool.mount / 'other', os.O_RDONLY | os.O_DIRECT) for pool in (a, b)]
                    peer_arm.touch(exist_ok=False)
                head_a = jobs.submit(a.overwrite, replacement)
                wait_for(arm.with_suffix('.entered').exists, 'first Pool held in actual member append')
                head_b = jobs.submit(b.overwrite, newer_b)
                wait_for(lambda: b.submissions() > b_submitted, 'second Pool handed off actual member append')
                if cross_read:
                    wait_for(peer_arm.with_suffix('.entered').exists, 'second Pool held in actual member append')
                    assert not head_a.done() and not head_b.done()
                    read_a = jobs.submit(direct, fds[0])
                    wait_for(read_arm.with_suffix('.entered').exists, 'first Pool held in actual READ pread', timeout=1.5)
                    read_b = jobs.submit(direct, fds[1])
                    if reader_threads > 1:
                        assert read_b.result(timeout=1.25) == b.other_expected[4096:65536 + 4096]
                        assert not read_a.done()
                    else:
                        time.sleep(0.20)
                        assert not read_b.done() and not any(row[-1] == '1' for row in read_rows())
                    assert slots(a.image) == old and slots(b.image) == previous_b
                    assert not head_a.done() and not head_b.done()
                    release(read_arm)
                    assert read_a.result(timeout=1.25) == a.other_expected[4096:65536 + 4096]
                    assert read_b.result(timeout=1.25) == b.other_expected[4096:65536 + 4096]
                    readers = [{row[1] for row in read_rows() if row[-1] == str(index)} for index in range(2)]
                    assert [sum(row[-1] == str(index) for row in read_rows()) for index in range(2)] == [4, 4]
                    if reader_threads == 1:
                        assert len(readers[0] | readers[1]) == 1
                    else:
                        assert any(tid != read_rows()[0][1] for tid in readers[1])
                    print(mode, 'READ worker tids', *map(sorted, readers), flush=True)
                    release(peer_arm)
                    assert head_b.result(timeout=10) == 0
                elif workers == 1:
                    time.sleep(0.20)
                    assert not head_b.done() and slots(b.image) == previous_b
                    assert not any(row.endswith(str(b.image)) for row in trace_lines()[old_count:])
                    release(arm)
                    assert head_b.result(timeout=15) == 0
                else:
                    assert head_b.result(timeout=10) == 0
                if cross_read or workers > 1:
                    assert not head_a.done() and not arm.with_suffix('.release').exists()
                    assert slots(a.image) == old and slots(b.image) != previous_b
                release(arm)
                assert head_a.result(timeout=10) == 0
                rows = trace_lines()[old_count:]
                first_a = next(row for row in rows if row.endswith(str(a.image)))
                first_b = next(row for row in rows if row.endswith(str(b.image)))
                assert (first_a.split()[1] == first_b.split()[1]) == (workers == 1)
                print(mode, 'WRITE worker tids', first_a.split()[1], first_b.split()[1], flush=True)
                for pool in (a, b):
                    result = json.loads(sp.check_output([cli, 'pool', 'scrub', pool.name, '--json'], env=env, timeout=30))
                    assert result['pass'] and result['blocks_clean'] > 0, result
                    print(mode, pool.name, 'clean blocks', result['blocks_clean'], flush=True)
            finally:
                for gate in (read_arm, peer_arm, arm):
                    release(gate)
            for fd in fds:
                os.close(fd)
        for pool in (a, b):
            pool.verify_cold()
        print(mode, 'exact cold data, peer and guard on each Pool', flush=True)
        sys.exit(0)
    if mode == 'native-interrupt':
        (case / 'replacement').write_bytes(replacement)
        # os.fsync transparently retries EINTR. Use the actual libc syscall
        # from a separately signalled process and capture its first errno.
        child = sp.Popen([sys.executable, '-c', '''
import ctypes, os, signal, sys
signal.signal(signal.SIGUSR1, lambda num, frame: None)
libc = ctypes.CDLL(None, use_errno=True)
fd = os.open(sys.argv[1], os.O_RDWR)
with open(sys.argv[2], 'rb') as repl:
    data = repl.read()
assert os.pwrite(fd, data, 0) == len(data)
assert libc.fsync(fd) == -1
print(ctypes.get_errno(), flush=True)
''', a.mount / 'data', case / 'replacement'], stdout=sp.PIPE,
                         stderr=sp.PIPE)
        try:
            wait_for(lambda: arm.with_suffix('.entered').exists(), 'interrupt real member transfer')
            child.send_signal(signal.SIGUSR1)
            line, error = child.communicate(timeout=5)
            assert (child.returncode, line.strip(), error) == (0, str(errno.EINTR).encode(), b'')
            assert not arm.with_suffix('.release').exists() and slots(a.image) == old
            assert a.overwrite(replacement) == errno.EIO
            print(mode, 'kernel interrupt settled the original reply while member remained held', flush=True)
        finally:
            kill(child)
            kill(provider)
        a.verify_cold()
        print(mode, 'exact predecessor, disjoint file and guard on cold reopen', flush=True)
        sys.exit(0)
    with ThreadPoolExecutor(max_workers=8 if mode == 'native-order' else 3) as jobs:
        if mode.startswith('native-read'):
            cold_peer = os.open(a.mount / 'other', os.O_RDONLY | os.O_DIRECT)
            conflicting = os.open(a.mount / 'data', os.O_RDONLY | os.O_DIRECT)
        if mode.startswith('native-body'):
            peer_fd = os.open(a.mount / 'other', os.O_RDWR)
            head_fd = os.open(a.mount / 'data', os.O_RDWR)
        first = jobs.submit(a.overwrite, replacement)
        try:
            if mode not in ('smoke', 'dependency-stock'):
                wait_for(lambda: arm.with_suffix('.entered').exists(), 'first real member transfer')
            if mode == 'dependency':
                wait_for(lambda: b'qa-ordinary-dependencies-posted ' in a.log.read_bytes(),
                         'mounted caller posted immutable leaves and parent')
                def owner_charge():
                    for row in a.log.read_text().splitlines():
                        if row.startswith('qa-ordinary-materialization-held '):
                            _, inode, retained, charged = row.split()
                            return int(inode), int(retained), int(charged)
                wait_for(owner_charge, 'accepted materialization owns dirty bytes and claim')
                inode, retained, charged = owner_charge()
                assert retained == len(replacement) and charged > retained
                installed = f'qa-ordinary-materialization-installed {inode}'.encode()
                assert installed not in a.log.read_bytes()
                rows = trace_lines()[old_count:]
                assert len(rows) == 1 and rows[0].endswith(str(a.image)), rows
                assert not first.done() and slots(a.image) == old
                print(mode, 'held ordinary content append:', rows[0].split()[2:4], flush=True)
                arm.with_suffix('.release').touch()
                assert first.result(timeout=15) == 0 and installed in a.log.read_bytes()
                print('materialization: retained dirty bytes and storage claim:', retained, charged, flush=True)
            elif mode == 'dependency-stock':
                assert first.result(timeout=15) == 0
                assert a.submissions() == a_submitted == 0 and not trace_lines()
                assert b'qa-ordinary-dependencies-posted ' not in a.log.read_bytes()
            elif mode in ('one', 'two', 'queued'):
                assert not first.done()
                b_submitted = b.submissions()
                second = jobs.submit(b.overwrite, replacement)
                wait_for(lambda: b.submissions() > b_submitted, 'second Pool submitted real write')
                if mode == 'queued':
                    assert not second.done()
                    previous_b = slots(b.image)
                    uuid, = [line.split()[-1] for line in b.log.read_text().splitlines() if 'pool uuid:' in line]
                    with (Path('/run/tidefs/import') / uuid).open('rb') as claim:
                        def available():
                            try:
                                fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            except BlockingIOError:
                                return False
                            fcntl.flock(claim, fcntl.LOCK_UN)
                            return True
                        assert not available()
                        begin = time.monotonic()
                        kill(b.owner)
                        assert b.owner.returncode == -signal.SIGKILL
                        held_after_death = not available()
                        trace_after_death = trace_lines()[old_count:]
                        print('queued custody after SIGKILL:', held_after_death,
                              'seconds:', time.monotonic() - begin, 'worker entries:', trace_after_death, flush=True)
                        assert not first.done() and not arm.with_suffix('.release').exists()
                        assert not any(line.endswith(str(b.image)) for line in trace_after_death)
                        assert slots(b.image) == previous_b
                        time.sleep(0.15)
                        assert not first.done() and held_after_death and not available()
                        # A FUSE unmount or a waiting request may take longer than
                        # the controlled hold. Drain the provider before either.
                        arm.with_suffix('.release').touch()
                        assert first.result(timeout=15) == 0
                        wait_for(available, 'queued member released import exclusion')
                        assert any(line.endswith(str(b.image)) for line in trace_lines()[old_count:])
                    b.stop()
                    assert second.result(timeout=12) in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO)
                    assert slots(b.image) == previous_b
                    print(mode, 'owner killed; exact claim held while queued, released after transfer without selection', flush=True)
                elif mode == 'one':
                    time.sleep(0.15)
                    assert not second.done() and not any(line.endswith(str(b.image)) for line in trace_lines()[old_count:])
                else:
                    assert second.result(timeout=12) == 0 and not first.done()
                if mode != 'queued':
                    arm.with_suffix('.release').touch()
                    assert first.result(timeout=15) == 0 and second.result(timeout=15) == 0
                    rows = trace_lines()[old_count:]
                    first_a = next(line for line in rows if line.endswith(str(a.image)))
                    first_b = next(line for line in rows if line.endswith(str(b.image)))
                    assert (first_a.split()[1] == first_b.split()[1]) == (mode == 'one'), rows
                    print(mode, 'worker identity:', first_a, first_b, flush=True)
            elif mode == 'same':
                assert not first.done()
                started = case / 'second-started'
                def peer():
                    started.touch(exist_ok=False)
                    return a.overwrite(replacement, 'other')
                second = jobs.submit(peer)
                wait_for(started.exists, 'same-mount disjoint client started')
                time.sleep(0.35)
                assert not first.done() and not second.done()
                assert a.submissions() == a_submitted + 1 and len(trace_lines()) == old_count + 1
                arm.with_suffix('.release').touch()
                assert first.result(timeout=15) == 0 and second.result(timeout=15) == 0
                assert a.submissions() >= a_submitted + 2
                print(mode, 'no second provider transfer during the first hold despite a spare worker', flush=True)
            elif mode.startswith('native-read'):
                def direct(fd, offset, length):
                    with mmap.mmap(-1, length) as target:
                        count = os.preadv(fd, [target], offset)
                        return target[:count]
                try:
                    assert not first.done() and not read_trace.exists()
                    later = jobs.submit(direct, cold_peer, 4096, 65536)
                    if mode in ('native-read-loss', 'native-read-timeout'):
                        wait_for(lambda: read_arm.with_suffix('.entered').exists(), 'held READ pread')
                        assert not later.done() and not first.done() and slots(a.image) == old
                        if mode == 'native-read-loss':
                            kill(read_provider)
                        try:
                            later.result(timeout=6)
                            raise AssertionError('unconfirmed read returned data')
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        assert not first.done() and slots(a.image) == old
                        arm.with_suffix('.release').touch()
                        if mode == 'native-read-loss':
                            assert first.result(timeout=15) == 0
                        else:
                            assert read_provider.poll() is None
                            assert first.result(timeout=15) == errno.EIO and slots(a.image) == old
                            uuid, = [line.split()[-1] for line in a.log.read_text().splitlines() if 'pool uuid:' in line]
                            with (Path('/run/tidefs/import') / uuid).open('rb') as claim:
                                kill(a.owner)
                                try:
                                    fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                                except BlockingIOError:
                                    pass
                                else:
                                    raise AssertionError('timed-out delegated READ lost custody at owner death')
                                kill(read_provider)
                                fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            print(mode, 'exact import record locked after owner death until READ provider exited', flush=True)
                        print(mode, 'EIO for read while write held; exact write result on resume', flush=True)
                    else:
                        assert later.result(timeout=6) == seed[4096:4096 + 65536]
                        read_rows = read_trace.read_text().splitlines()
                        assert len(read_rows) == 4, read_rows  # manifest and payload, each with receipt
                        blocked = jobs.submit(direct, conflicting, 4096, 65536)
                        time.sleep(0.35)
                        assert not blocked.done() and not first.done()
                        assert read_trace.read_text().splitlines() == read_rows and slots(a.image) == old
                        assert not arm.with_suffix('.release').exists()
                        arm.with_suffix('.release').touch()
                        assert first.result(timeout=15) == 0
                        assert blocked.result(timeout=15) == replacement[4096:4096 + 65536]
                        scrub = sp.run([cli, 'pool', 'scrub', a.name, '--json'], env=env,
                                       check=True, capture_output=True, timeout=30)
                        result = json.loads(scrub.stdout)
                        assert result['pass'] and result['blocks_clean'] > 0, result
                        print(mode, '65536 exact peer bytes from shared READ before release; conflicting READ waited;',
                              'clean scrub blocks:', result['blocks_clean'], flush=True)
                finally:
                    arm.with_suffix('.release').touch(exist_ok=True)
                    for fd in (cold_peer, conflicting):
                        try:
                            os.close(fd)
                        except OSError as error:
                            # The kernel still issues FLUSH on close; a fenced
                            # live Pool must reject it without touching media.
                            if mode != 'native-read-timeout' or error.errno not in (errno.EIO, errno.ENOTCONN):
                                raise
            elif mode.startswith('native-body'):
                peer_data = b"peer\x00" * (len(seed) // 5) + b"!" * (len(seed) % 5)
                try:
                    later = jobs.submit(os.pwrite, peer_fd, peer_data, 0)
                    if mode != 'native-body-one':
                        wait_for(lambda: b'qa-successor-body-collected held=true' in a.log.read_bytes(),
                                 'peer body prepared on shared WRITE before release', timeout=1.8)
                    else:
                        time.sleep(0.35)
                        assert b'qa-successor-body-collected ' not in a.log.read_bytes()
                    assert not first.done() and not later.done() and slots(a.image) == old
                    assert not arm.with_suffix('.release').exists()
                    worker = (case / 'provider.log').read_text() if mode != 'native-body-one' else ''
                    if mode != 'native-body-one':
                        assert 'qa-successor-worker ' in worker and ' 131072 ' in worker, worker
                    if mode == 'native-body-loss':
                        kill(provider)
                        assert first.result(timeout=15) == errno.EIO
                        assert later.exception(timeout=15).errno == errno.EIO
                        assert slots(a.image) == old and b'qa-successor-body-attached' not in a.log.read_bytes()
                        print(mode, 'prepared body rejected after head worker loss; selectors unchanged', flush=True)
                    else:
                        conflicting = jobs.submit(os.pwrite, head_fd, replacement, 0)
                        time.sleep(0.1)
                        assert not conflicting.done() and not first.done() and not later.done()
                        arm.with_suffix('.release').touch()
                        assert first.result(timeout=15) == 0
                        assert later.result(timeout=15) == len(peer_data)
                        assert b'qa-successor-body-attached ' in a.log.read_bytes()
                        assert conflicting.result(timeout=15) == len(replacement)
                        os.fsync(peer_fd)
                        os.fsync(head_fd)
                        a.other_expected = peer_data
                        scrub = sp.run([cli, 'pool', 'scrub', a.name, '--json'], env=env,
                                       check=True, capture_output=True, timeout=30)
                        result = json.loads(scrub.stdout)
                        assert result['pass'] and result['blocks_clean'] > 0, result
                        print(mode, 'worker:', (case / 'provider.log').read_text().strip(),
                              'clean blocks:', result['blocks_clean'], flush=True)
                finally:
                    arm.with_suffix('.release').touch(exist_ok=True)
                    for fd in (peer_fd, head_fd):
                        try:
                            os.close(fd)
                        except OSError as error:
                            if mode != 'native-body-loss' or error.errno not in (errno.EIO, errno.ENOTCONN):
                                raise
            elif mode == 'native-order':
                assert not first.done() and slots(a.image) == old
                # The cohort exceeds the receiver FIFO. Requests beyond its
                # cap must survive in the kernel, not be dropped or failed.
                started = [case / f'follower-{i}' for i in range(7)]
                def follower(index):
                    started[index].touch(exist_ok=False)
                    if index == 0:
                        return a.overwrite(replacement, 'other')
                    return (a.mount / 'guard').read_bytes()
                later = [jobs.submit(follower, i) for i in range(len(started))]
                wait_for(lambda: all(mark.exists() for mark in started), 'native followers submitted')
                time.sleep(0.35)
                assert not first.done() and not any(job.done() for job in later)
                assert slots(a.image) == old
                arm.with_suffix('.release').touch()
                assert first.result(timeout=15) == 0
                assert later[0].result(timeout=15) == 0
                assert all(job.result(timeout=15) == a.guard for job in later[1:])
                print(mode, '7 ordinary followers drained without an early reply, lost request, or selector change', flush=True)
            elif mode in ('short', 'lost', 'native-loss'):
                if mode in ('lost', 'native-loss'):
                    assert not first.done()
                    kill(provider)
                assert first.result(timeout=15) == errno.EIO
                # The exact staged prefix did not acquire selection authority.
                assert slots(a.image)[:2] == old[:2]
                assert a.overwrite(replacement) == errno.EIO
                assert slots(a.image)[:2] == old[:2]
                assert a.submissions() == a_submitted + 1
                print(mode, 'original and retry refused, normal selectors unchanged', flush=True)
            else:
                assert first.result(timeout=15) == 0
                assert a.submissions() > a_submitted
        finally:
            arm.with_suffix('.release').touch(exist_ok=True)
    for pool in peers:
        pool.verify_cold()
    print(mode, 'exact cold data, peer and guard', flush=True)
except Exception:
    for log in sorted(case.rglob('*.log')):
        print(log.relative_to(case), log.read_text(), file=sys.stderr)
    print('trace:', *trace_lines(), sep='\n', file=sys.stderr)
    if read_trace.exists():
        print('READ trace:', read_trace.read_text(), file=sys.stderr)
    raise
finally:
    for pool in peers:
        pool.stop()
    kill(provider)
    kill(read_provider)
