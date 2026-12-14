# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Direct I/O to two canonical block carriers sharing one quota-backed tier."""
import contextlib
import ctypes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import errno
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import signal
import socket
import secrets
import struct
import subprocess as sp
import sys
import tempfile
import time
import threading

CLI, ROOT, DEVICE = sys.argv[1:4]
RACE = sys.argv[4:] == ['race']
HOLE_REFILL = sys.argv[4:] in (['hole-refill'], ['hole-refill-control'])
HOLE_CONTROL = sys.argv[4:] == ['hole-refill-control']
GROWTH_RACE = sys.argv[4:] == ['growth-refusal-new-root']
GROWTH_STALE = sys.argv[4:] == ['growth-retry-stale']
GROWTH_RETRY = sys.argv[4:] == ['growth-retry'] or GROWTH_STALE
GROWTH_REFUSAL = sys.argv[4:] == ['growth-refusal'] or GROWTH_RETRY or GROWTH_RACE
FIRST_PREFIX_CONTROL = sys.argv[4:] == ['first-prefix-control']
FIRST_PREFIX_RACE = sys.argv[4:] == ['first-prefix-new-root']
FIRST_PREFIX = sys.argv[4:] == ['first-prefix'] or FIRST_PREFIX_CONTROL or FIRST_PREFIX_RACE
DAMAGE = sys.argv[4:] == ['reuse-damaged']
REUSE = sys.argv[4:] == ['reuse'] or DAMAGE
SELECTIVE_S3 = sys.argv[4:] == ['selective-pressure-s3']
SELECTIVE = sys.argv[4:] == ['selective-pressure'] or SELECTIVE_S3
REMOVED_PACK = sys.argv[4:] == ['removed-pack']
REUSE_BOUNDARY = sys.argv[4:] == ['reuse-boundary'] or SELECTIVE
SHORT_REUSE = sys.argv[4:] == ['reuse-short'] or REUSE_BOUNDARY
FULL = sys.argv[4:] == ['full']
LINK_SPACE = sys.argv[4:] == ['link-space']
MIRROR_GROWTH = sys.argv[4:] == ['mirror-growth']
MIRROR_QUOTA_RETRY = sys.argv[4:] == ['mirror-quota-retry']
MIRROR = sys.argv[4:] == ['mirror-capacity'] or MIRROR_GROWTH or MIRROR_QUOTA_RETRY
MIRROR_READBACK = sys.argv[4:] == ['mirror-readback']
MIRROR_STOP_PUT = sys.argv[4:] in (['mirror-stop-put'], ['mirror-stale-put'])
MIRROR_STALE = sys.argv[4:] in (['mirror-stale-put'], ['mirror-stale-get'])
MIRROR_STOP = MIRROR_STOP_PUT or MIRROR_STALE or sys.argv[4:] == ['mirror-stop-get']
MIRROR_OVERFLOW = sys.argv[4:] == ['mirror-overflow-s3']
MIRROR_PAYLOAD = sys.argv[4:] == ['verified-payload-s3']
RETIRE_SYNC = sys.argv[4:] == ['retire-sync']
CUSTODY_CONTROL = sys.argv[4:] == ['custody-control']
CUSTODY = sys.argv[4:] == ['custody-limit'] or CUSTODY_CONTROL
NODE_LOSS = sys.argv[4:] == ['node-custody-loss']
NODE_CUSTODY = sys.argv[4:] == ['node-custody'] or NODE_LOSS
NODE_POLICY = sys.argv[4:] == ['node-custody-policy']
NODE_QUOTA_LOSS = sys.argv[4:] == ['node-quota-loss']
DETACH_MISSING = sys.argv[4:] == ['detach-missing']
DETACH_REFUSE = DETACH_MISSING or sys.argv[4:] == ['detach-refused']
LIVE_REFUSAL_DETACH = sys.argv[4:] == ['live-refusal-detach']
UNLINK_REFUSAL_DETACH = sys.argv[4:] == ['unlink-refusal-detach']
LINK_READBACK = sys.argv[4:] == ['link-readback-s3']
LINK_SYNC_S3 = sys.argv[4:] == ['link-sync-s3'] or LINK_READBACK
LINK_SYNC = sys.argv[4:] == ['link-sync'] or LINK_SYNC_S3
HEADER_REFUSAL = sys.argv[4:] == ['retire-header-refusal']
HEADER_S3 = sys.argv[4:] == ['retire-header-s3']
RETIRE_HEADER = sys.argv[4:] == ['retire-header'] or HEADER_REFUSAL or HEADER_S3
SHARED = sys.argv[4:] == ['shared-project']
SHARED_INODES = sys.argv[4:] == ['shared-inodes']
CONTRACT = sys.argv[4:] == ['shared-contract']
LAYERED = sys.argv[4:] == ['layered']
IDENTITY = sys.argv[4:] == ['quota-identity']
HARD_LIMITS = sys.argv[4:] == ['hard-limits']
HARD_INODE_LIMITS = sys.argv[4:] == ['hard-inode-limits']
LIVE_HARD_LIMITS = sys.argv[4:] == ['live-hard-limits'] or HARD_INODE_LIMITS
QUOTA_OWNER = sys.argv[4:] == ['quota-owner']
RECEIPT_QUOTA_OWNER = sys.argv[4:] == ['receipt-quota-owner']
RECEIPT_QUOTA_LIMIT = sys.argv[4:] == ['receipt-quota-limit']
RECEIPT_QUOTA_CHARGE = sys.argv[4:] == ['receipt-quota-charge']
INSTALL_PACK_CHARGE = sys.argv[4:] == ['install-pack-charge']
RETIRE_QUOTA_OWNER = sys.argv[4:] == ['retire-quota-owner']
RETIRE_QUOTA_CHARGE = sys.argv[4:] == ['retire-quota-charge']
LEGACY_QUOTA_OWNER = sys.argv[4:] == ['legacy-quota-owner']
UNMARKED_QUOTA_OWNER = sys.argv[4:] == ['unmarked-quota-owner'] or LEGACY_QUOTA_OWNER
STAGE_QUOTA_IDENTITY = sys.argv[4:] == ['stage-quota-identity']
LIVE_QUOTA_OWNER = sys.argv[4:] == ['live-quota-owner'] or UNMARKED_QUOTA_OWNER
PAYLOAD_FAULT = sys.argv[4:] == ['payload-fault']
WRONG_INODE_READ = sys.argv[4:] == ['wrong-inode-read']
BUSY = sys.argv[4:] == ['busy-directory']
ANONYMOUS = sys.argv[4:] == ['anonymous-stage']
STAGE_EIO = sys.argv[4:] in (['anonymous-write-eio'], ['anonymous-sync-eio'], ['anonymous-sync-eio-control'])
READONLY_S3 = sys.argv[4:] == ['readonly-tier-s3']
READONLY_TIER = sys.argv[4:] == ['readonly-tier'] or READONLY_S3
PREFIX_STALE = sys.argv[4:] == ['readonly-prefix-stale-s3']
PREFIX_S3 = sys.argv[4:] == ['readonly-prefix-s3'] or PREFIX_STALE
PREFIX = sys.argv[4:] == ['readonly-prefix'] or PREFIX_S3
READONLY_UNLINK_S3 = sys.argv[4:] == ['readonly-unlink-s3']
READONLY_UNLINK = sys.argv[4:] == ['readonly-unlink'] or READONLY_UNLINK_S3
INTERRUPT_S3 = sys.argv[4:] == ['wait-interrupt-s3']
INTERRUPT = sys.argv[4:] == ['wait-interrupt'] or INTERRUPT_S3
SLOT_REUSE = sys.argv[4:] == ['canonical-slot-reuse']
PACK_START = sys.argv[4:] == ['pack-start-refusal']
assert not sys.argv[4:] or any((RACE, HOLE_REFILL, GROWTH_REFUSAL, REUSE, SHORT_REUSE, REMOVED_PACK, FULL, LINK_SPACE, MIRROR, MIRROR_READBACK, RETIRE_SYNC, CUSTODY, NODE_CUSTODY, NODE_POLICY, NODE_QUOTA_LOSS, DETACH_REFUSE, LIVE_REFUSAL_DETACH, UNLINK_REFUSAL_DETACH, SHARED, SHARED_INODES, CONTRACT, LAYERED, IDENTITY, HARD_LIMITS, LIVE_HARD_LIMITS, QUOTA_OWNER, RECEIPT_QUOTA_OWNER, RECEIPT_QUOTA_LIMIT, RECEIPT_QUOTA_CHARGE, INSTALL_PACK_CHARGE, RETIRE_QUOTA_OWNER, RETIRE_QUOTA_CHARGE, LIVE_QUOTA_OWNER, STAGE_QUOTA_IDENTITY, PAYLOAD_FAULT, WRONG_INODE_READ, BUSY,
                               ANONYMOUS, STAGE_EIO, READONLY_TIER, LINK_SYNC, RETIRE_HEADER, INTERRUPT, READONLY_UNLINK, PREFIX, MIRROR_PAYLOAD, SLOT_REUSE, PACK_START, MIRROR_OVERFLOW, MIRROR_STOP, FIRST_PREFIX))
ROOT = Path(ROOT)
BLOCK = 4096
SYS_RESOURCE = 1 << 24
BLKDISCARD = 0x1277


def until(fn, detail, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = fn()
        if value:
            return value
        time.sleep(0.02)
    raise AssertionError(detail())


def project_charge(project):
    raw = sp.check_output([ROOT / 'quota', DEVICE, str(project)], text=True, timeout=10)
    limit, used = map(int, raw.split())
    return limit, used


def quota(project):
    kib, used = project_charge(project)
    assert used <= 1024 * kib, (project, used, kib)
    return used


def mirrored_bytes(path, expected):
    until(path.is_file, lambda: f'no mirrored object {path.name}')
    assert path.read_bytes() == expected, f'mirror differs for {path.name}'


class Volume:
    def __init__(self, dataset, ident, project):
        self.project = project
        self.image = ROOT / f'member-{dataset}'
        self.directory = ROOT / 'tier' / dataset
        self.pool = ident * 16
        self.target = self.pool + '/' + '04' * 16
        self.common = ['--canonical-member', '08' * 16, '--devices', self.image]
        self.offline('pool', 'create', self.pool, '--file-devices', '--member-bytes', '16777216')
        size = '45056' if MIRROR_OVERFLOW and dataset == 'a' else '16384'
        if MIRROR_READBACK and dataset == 'a':
            size = '524288'
        if REMOVED_PACK and dataset == 'a':
            size = '24576'
        self.floor = self.offline('volume', 'create', self.target, '--size', size)['generation']

    def offline(self, *args):
        return json.loads(sp.check_output([CLI, *args, '--json', *self.common], timeout=30))

    @property
    def diskseq(self):
        return int((self.sysfs / 'diskseq').read_text())

    @contextlib.contextmanager
    def attached(self, tag, follow=False, readonly=False, crash=False, gate=None, link_trace=None,
                 mirror=(), retire_gate=None, pack_dir=None, stage_gate=None, create_trace=None,
                 link_sync_gate=None, retire_header_gate=None, pack_bytes=12288, interrupt_wait=False, keep_link_sync=False, mirror_read_gate=None, link_readback=False, stop_timeout=20,
                 quota_identity=None, stage_release=None, quota_max_kib=None, require_quota_owner=False,
                 pack_trace=None, alloc_probe=None, quota_max_inodes=None, stage_fail=None,
                 two_linked_packs=False, custody_bytes=None):
        log = ROOT / f'{self.directory.name}-{tag}.log'
        args = [CLI, 'block', 'attach', self.target,
                '--minimum-generation', str(self.floor), '--queue-depth', '8', *self.common]
        if follow or pack_dir is not None:
            args += ['--pack-copy-dir', pack_dir or self.directory, '--pack-bytes', str(pack_bytes)]
        if follow:
            args += ['--pack-follow']
        args += mirror
        if quota_identity is not None:
            args += ['--pack-quota-identity', quota_identity]
        if quota_max_kib is not None:
            args += ['--pack-quota-max-kib', quota_max_kib]
        if quota_max_inodes is not None:
            args += ['--pack-quota-max-inodes', quota_max_inodes]
        if custody_bytes is not None:
            args += ['--pack-custody-bytes', str(custody_bytes)]
        if require_quota_owner:
            args += ['--require-pack-quota-owner']
        if readonly:
            args += ['--read-only']
        if link_trace is not None:
            args = ['strace', '-D', '-f', '-qq', '-s', '120', '-e', 'trace=linkat',
                    '-e', 'inject=linkat:error=ENOSPC:when=2', '-o', link_trace, *args]
        if create_trace is not None:
            args = ['strace', '-D', '-ff', '-qq', '-y', '-e', 'trace=openat', '-o', create_trace, *args]
        if pack_trace is not None:
            args = ['strace', '-D', '-ff', '-qq', '-yy', '-s', '0', '-e', 'trace=pread64', '-o', pack_trace, *args]
        env = None
        if gate is not None:
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'hold-edquot.so'),
                       TIDEFS_TEST_EDQUOT_DIRECTORY=str(self.directory),
                       TIDEFS_TEST_EDQUOT_GATE=str(gate))
        if retire_gate is not None:
            assert gate is None
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'hold-retire-sync.so'),
                       TIDEFS_TEST_RETIRE_DIR=str(self.directory),
                       TIDEFS_TEST_RETIRE_GATE=str(retire_gate))
        if stage_gate is not None:
            assert env is None
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'hold-stage-sync.so'),
                       TIDEFS_TEST_STAGE_DIR=str(self.directory),
                       TIDEFS_TEST_STAGE_GATE=str(stage_gate))
            if stage_release is not None:
                env['TIDEFS_TEST_STAGE_RELEASE'] = str(stage_release)
            if stage_fail is not None:
                env['TIDEFS_TEST_STAGE_FAIL'] = stage_fail
        if link_sync_gate is not None:
            assert env is None
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'hold-link-sync.so'),
                       TIDEFS_TEST_LINK_DIR=str(self.directory),
                       TIDEFS_TEST_LINK_GATE=str(link_sync_gate))
            if link_readback:
                env['TIDEFS_TEST_FAIL_LINK_READBACK'] = '1'
            if keep_link_sync:
                env['TIDEFS_TEST_KEEP_LINK_SYNC'] = '1'
            if two_linked_packs:
                assert keep_link_sync and not link_readback
                env['TIDEFS_TEST_TWO_LINKED_PACKS'] = '1'
        if retire_header_gate is not None:
            assert env is None
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'hold-retire-header.so'),
                       TIDEFS_TEST_HEADER_GATE=str(retire_header_gate))
        if mirror_read_gate is not None:
            assert env is None
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'hold-mirror-read.so'),
                       TIDEFS_TEST_MIRROR_DIR=str(self.directory),
                       TIDEFS_TEST_MIRROR_GATE=str(mirror_read_gate))
        if interrupt_wait:
            assert env is None
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'wait-signal.so'))
        if alloc_probe is not None:
            assert env is None
            env = dict(os.environ, LD_PRELOAD=str(ROOT / 'readback-alloc.so'),
                       TIDEFS_FRAME_ALLOC_LOG=str(alloc_probe))
        with log.open('xb') as fd:
            child = sp.Popen(args, stdout=fd, stderr=sp.STDOUT, stdin=sp.DEVNULL, env=env)
        try:
            def serving():
                assert child.poll() is None, log.read_text()
                return re.search(r'^tidefs ublk carrier: serving (/dev/ublkb\d+)$', log.read_text(), re.M)
            path = until(serving, log.read_text)[1]
            self.pid = child.pid
            status = dict(line.split(':', 1) for line in Path(f'/proc/{child.pid}/status').read_text().splitlines())
            assert all(int(status[key], 16) & SYS_RESOURCE for key in ('CapEff', 'CapBnd')), status
            self.sysfs = Path('/sys/class/block', Path(path).name)
            flags = os.O_DIRECT | os.O_CLOEXEC | (os.O_RDONLY if readonly else os.O_RDWR)
            direct = until(lambda: os.open(path, flags) if Path(path).exists() else None, log.read_text)
            try:
                yield direct, log
                if crash:
                    # Do not let closing the direct fd or TERM drain the owner.
                    child.kill()
                    assert child.wait(timeout=10) == -signal.SIGKILL, log.read_text()
            finally:
                os.close(direct)
            if not crash:
                child.send_signal(signal.SIGTERM)
                assert child.wait(timeout=stop_timeout) == 0, log.read_text()
            until(lambda: not self.sysfs.exists(), log.read_text)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)

    def packs(self):
        return set(self.directory.glob('*.tpack'))


def write(disk, value, offset=0):
    with mmap.mmap(-1, BLOCK) as page:
        page[:] = bytes([value]) * BLOCK
        assert os.pwritev(disk, [page], offset) == BLOCK
    os.fsync(disk)


def exact(disk, value, offset=0):
    with mmap.mmap(-1, BLOCK) as page:
        assert os.preadv(disk, [page], offset) == BLOCK
        assert page[:] == bytes([value]) * BLOCK


def installed(volume, disk, value, old=None):
    p = until(lambda: next(iter(volume.packs() - ({old} if old else set())), None),
              lambda: f'no new pack for {volume.directory}')
    assert_pack_reads(p, disk, value)
    return p


def assert_pack_reads(p, disk, value, offset=0, seconds=15):
    # A name alone precedes verified readback. The worker's own verification
    # can open the file once; observe repeated opens through direct reads.
    api = ctypes.CDLL(None, use_errno=True)
    watch = api.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
    assert watch >= 0
    try:
        assert api.inotify_add_watch(watch, os.fsencode(p), 0x20 | 0x10) >= 0
        seen = 0
        def reads_pack():
            nonlocal seen
            exact(disk, value, offset)
            try:
                events = os.read(watch, 4096)
            except BlockingIOError:
                return False
            assert len(events) % 16 == 0
            seen += sum(int.from_bytes(events[i+4:i+8], sys.byteorder) == 0x20
                        for i in range(0, len(events), 16))
            return seen >= 2
        until(reads_pack, lambda: f'not reading from {p}', seconds)
    finally:
        os.close(watch)


@contextlib.contextmanager
def pack_open_count(path):
    api = ctypes.CDLL(None, use_errno=True)
    watch = api.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
    assert watch >= 0
    try:
        # Alternate IN_OPEN and IN_CLOSE_NOWRITE to prevent open events
        # from coalescing. A file watch carries no name in its records.
        assert api.inotify_add_watch(watch, os.fsencode(path), 0x20 | 0x10) >= 0
        opens = 0

        def count():
            nonlocal opens
            while True:
                try:
                    events = os.read(watch, 4096)
                except BlockingIOError:
                    return opens
                assert len(events) % 16 == 0
                for i in range(0, len(events), 16):
                    mask = int.from_bytes(events[i+4:i+8], sys.byteorder)
                    assert not mask & (0x4000 | 0x8000), 'pack watch overflowed or was lost'
                    opens += mask == 0x20

        yield count
    finally:
        os.close(watch)


def first_prefix(left, right):
    gate = ROOT / 'first-refusal'
    gate.mkdir()
    tail = 2 * BLOCK
    head_value = 0x21
    with right.attached('first-prefix', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with left.attached('first-prefix', follow=True, gate=gate) as (a, log):
            seq_a = left.diskseq
            try:
                until((gate / 'refused').exists, log.read_text)
                first, = left.packs()
                with first.open('rb') as pin:
                    inode = os.fstat(pin.fileno()).st_ino
                    assert project_charge(left.project) == (16, 4 * BLOCK)
                    exact(a, 0x21)
                    exact(a, 0x42, tail)
                    if FIRST_PREFIX_RACE:
                        head_value = 0x63
                        write(a, head_value)
                        exact(a, head_value)
                    (gate / 'release').touch()
                    until((gate / 'retry-refused').exists, log.read_text)
                    if FIRST_PREFIX_CONTROL or FIRST_PREFIX_RACE:
                        # The held descriptor prevents the discarded first
                        # pack's charge from funding an intermediate rebuild.
                        assert not left.packs() and os.fstat(pin.fileno()).st_nlink == 0
                        exact(a, head_value)
                        if FIRST_PREFIX_RACE:
                            print('stale refusal did not publish the first pack; exact successor bytes', flush=True)
                        else:
                            print('control discarded the first pack; exact member fallback', flush=True)
                    else:
                        assert left.packs() == {first} and first.stat().st_ino == inode
                        assert_pack_reads(first, a, 0x21)
                        with pack_open_count(first) as opens:
                            exact(a, 0x42, tail)
                            assert opens() == 0, 'tail read used the wrong pack'
                        print('first pack served reads after repeated EDQUOT; exact tail fallback', flush=True)
                    assert project_charge(left.project) == (16, 4 * BLOCK)
                    assert right.diskseq == seq_b
                    assert_pack_reads(sibling, b, 0x32)
                set_limit(left.project, 28)
                until(lambda: len(left.packs()) == 2, log.read_text)
                assert left.diskseq == seq_a
                # The first canonical frame for the tail begins before the
                # direct block and can start with zero padding.
                head = pack_at(left, head_value)
                (second,) = left.packs() - {head}
                assert_pack_reads(head, a, head_value)
                assert_pack_reads(second, a, 0x42, tail)
                assert project_charge(left.project) == (28, 7 * BLOCK)
                if not FIRST_PREFIX_CONTROL and not FIRST_PREFIX_RACE:
                    assert head == first and head.stat().st_ino == inode
            finally:
                (gate / 'release').touch()
        assert not left.packs() and quota(left.project) == BLOCK
        assert right.diskseq == seq_b
        assert_pack_reads(sibling, b, 0x32)
        with left.attached('first-prefix-cold', readonly=True) as (a, _):
            exact(a, head_value)
            exact(a, 0x42, tail)
    with right.attached('first-prefix-cold', readonly=True) as (b, _):
        exact(b, 0x32)
    print('PASS: both packs served on the original device after quota returned; both members reopened exact', flush=True)


def growth_refusal(left, right):
    gate = ROOT / 'edquot'
    gate.mkdir()
    tail = 2 * BLOCK
    tail_value = 0x78
    with left.attached('growth', follow=True, gate=gate) as (a, alog), \
            right.attached('growth', follow=True) as (b, blog):
        head = installed(left, a, 0x21)
        sibling = installed(right, b, 0x32)
        head_inode = head.stat().st_ino
        sibling_inode = sibling.stat().st_ino
        seq = left.diskseq, right.diskseq
        assert (quota(21), quota(22)) == (4 * BLOCK, 4 * BLOCK)
        write(a, 0x78, tail)
        def retry_refused():
            assert left.packs() == {head}, 'quota refusal withdrew the verified growth prefix'
            return (gate / 'retry-refused').exists()

        try:
            until((gate / 'refused').exists, alog.read_text)
            assert left.packs() == {head} and quota(21) == 4 * BLOCK
            exact(a, tail_value, tail)
            if GROWTH_RACE:
                # The kernel has refused allocation, but the worker has
                # not handled the error. This write supersedes its cut.
                tail_value = 0x63
                write(a, tail_value, tail)
                exact(a, tail_value, tail)
                assert head.stat().st_ino == head_inode
                print('synced a new root while the first real EDQUOT was held', flush=True)
            if GROWTH_RETRY:
                # The worker has verified the prefix and is stopped in the
                # first failed allocation. Do not send reads of the head
                # until the second refusal; any open is from the worker.
                with pack_open_count(head) as opens:
                    (gate / 'release').touch()
                    until(retry_refused, alog.read_text)
                    rereads = opens()
                    print(f'same-root quota retry: {rereads} prefix opens', flush=True)
                    assert rereads == 0, 'same-root retry reopened the verified prefix'
                    if GROWTH_STALE:
                        tail_value = 0x63
                        write(a, tail_value, tail)
                        until(opens, lambda: 'new root did not reverify the old prefix')
                        print('new root reverified the prefix before retrying', flush=True)
        finally:
            (gate / 'release').touch()

        until(retry_refused, alog.read_text)
        assert head.stat().st_ino == head_inode and quota(21) == 4 * BLOCK
        assert_pack_reads(head, a, 0x21)
        exact(a, tail_value, tail)
        assert_pack_reads(sibling, b, 0x32)
        assert sibling.stat().st_ino == sibling_inode and quota(22) == 4 * BLOCK
        # Make room without another member write or attachment. The old
        # verified prefix must be reused, not replaced to warm the new cut.
        set_limit(21, 28)
        def extended():
            packs = left.packs()
            assert head in packs and head.stat().st_ino == head_inode, 'prefix was replaced'
            return packs - {head} if len(packs) == 2 and quota(21) == 7 * BLOCK else None

        (new,) = until(extended, alog.read_text)
        assert new.stat().st_size == 3 * BLOCK
        assert_pack_reads(new, a, tail_value, tail)
        assert_pack_reads(head, a, 0x21)
        assert_pack_reads(sibling, b, 0x32)
        assert (left.diskseq, right.diskseq) == seq
    assert ' retired=2 ' in alog.read_text() and ' error=None' in alog.read_text(), alog.read_text()
    assert ' quota_bypasses=0 error=None' in blog.read_text(), blog.read_text()
    assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    with left.attached('growth-reopen', readonly=True) as (a, _):
        exact(a, 0x21)
        exact(a, 0, BLOCK)
        exact(a, tail_value, tail)
    with right.attached('growth-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print(alog.read_text(), blog.read_text(), sep='', end='', flush=True)
    print('PASS: repeated EDQUOT preserved the verified prefix; added pack after quota increase', flush=True)


def hole_refill(left, right):
    gate = ROOT / 'edquot'
    gate.mkdir()
    tail = 2 * BLOCK
    with left.attached('hole', follow=True, gate=gate) as (a, alog), \
            right.attached('hole', follow=True) as (b, _):
        suffix = until(lambda: next(iter(left.packs()), None), alog.read_text)
        assert_pack_reads(suffix, a, 0x21, tail)
        inode = suffix.stat().st_ino
        sibling = installed(right, b, 0x32)
        seq = left.diskseq, right.diskseq
        assert (quota(21), quota(22)) == (4 * BLOCK, 4 * BLOCK)
        write(a, 0x78)
        try:
            until((gate / 'refused').exists, alog.read_text)
            assert left.packs() == {suffix} and quota(21) == 4 * BLOCK
            exact(a, 0x78)
        finally:
            (gate / 'release').touch()
        if HOLE_CONTROL:
            until(lambda: suffix not in left.packs(), alog.read_text)
            print('Observed control retire the unchanged suffix after EDQUOT', flush=True)
        else:
            until((gate / 'retry-refused').exists, alog.read_text)
            assert left.packs() == {suffix} and suffix.stat().st_ino == inode and quota(21) == 4 * BLOCK
            assert_pack_reads(suffix, a, 0x21, tail)
        exact(a, 0x78)
        exact(a, 0, BLOCK)
        exact(a, 0x21, tail)
        assert_pack_reads(sibling, b, 0x32)
        set_limit(21, 28)
        if not HOLE_CONTROL:
            (new,) = until(lambda: left.packs() - {suffix}, alog.read_text)
            assert_pack_reads(new, a, 0x78)
            assert suffix.stat().st_ino == inode and quota(21) == 7 * BLOCK
            assert_pack_reads(suffix, a, 0x21, tail)
        assert (left.diskseq, right.diskseq) == seq
    assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    with left.attached('hole-reopen', readonly=True) as (a, _):
        exact(a, 0x78)
        exact(a, 0, BLOCK)
        exact(a, 0x21, tail)
    with right.attached('hole-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print(alog.read_text(), end='', flush=True)
    print(f'PASS: {"retired" if HOLE_CONTROL else "preserved"} the unchanged suffix under EDQUOT; both members reopened exact', flush=True)


def quota_publication_race(left, right):
    gate = ROOT / 'edquot'
    gate.mkdir()
    failure = None
    with left.attached('race', follow=True, gate=gate) as (a, alog), \
            right.attached('race', follow=True) as (b, blog):
        old_a = installed(left, a, 0x21)
        old_b = installed(right, b, 0x32)
        inode_b = old_b.stat().st_ino
        seq_a, seq_b = left.diskseq, right.diskseq
        assert (quota(21), quota(22)) == (4 * BLOCK, 4 * BLOCK)
        write(a, 0x45)
        try:
            until((gate / 'refused').exists, alog.read_text)
            assert left.packs() == {old_a} and quota(21) == 4 * BLOCK
            write(a, 0x78)
            exact(a, 0x78)
            exact(b, 0x32)
            print('Committed successor while the real EDQUOT was held', flush=True)
        finally:
            (gate / 'release').touch()
        try:
            new_a = installed(left, a, 0x78, old_a)
            assert left.packs() == {new_a} and quota(21) == 4 * BLOCK
        except AssertionError as error:
            # Collect detach reports even when the control cannot install.
            failure = error
        assert left.diskseq == seq_a and right.diskseq == seq_b
        assert installed(right, b, 0x32) == old_b and old_b.stat().st_ino == inode_b
        assert right.packs() == {old_b} and quota(22) == 4 * BLOCK
        exact(a, 0x78)
        exact(b, 0x32)
    report, sibling = alog.read_text(), blog.read_text()
    print(report, sibling, sep='', end='', flush=True)
    assert not left.packs() and not right.packs()
    assert (quota(21), quota(22)) == (BLOCK, BLOCK)
    for v, value in ((left, 0x78), (right, 0x32)):
        with v.attached('race-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    if failure:
        raise failure
    # The obsolete refusal does not authorize retirement. The current
    # cut must refuse its own allocation before it can replace the pack.
    assert (gate / 'retry-refused').exists()
    assert ' retired=2 ' in report and ' quota_bypasses=2 error=None' in report, report
    assert re.search(r'auxiliary pack reads=[1-9]\d* fallbacks=0 retired=1 ', sibling), sibling
    assert ' quota_bypasses=0 error=None' in sibling, sibling
    print('PASS: successor installed at unchanged quota; sibling stayed cached and both reopened exact', flush=True)


def shared_project(left, right):
    # The 20 KiB hard limit holds the two directory blocks and one pack.
    project = left.project
    assert right.project == project and quota(project) == 2 * BLOCK
    gate = ROOT / 'shared-edquot'
    gate.mkdir()
    with contextlib.ExitStack() as contender, contextlib.ExitStack() as pins:
        try:
            with left.attached('shared', follow=True) as (a, alog):
                pack = installed(left, a, 0x21)
                pinned = pins.enter_context(pack.open('rb'))
                assert quota(project) == 5 * BLOCK
                b, blog = contender.enter_context(right.attached('shared', follow=True, gate=gate))
                seq = right.diskseq
                until((gate / 'refused').exists, blog.read_text)
                assert left.packs() == {pack} and not right.packs() and quota(project) == 5 * BLOCK
                assert_pack_reads(pack, a, 0x21)
                exact(b, 0x32)
            # Left's clean detach unlinks its pack. The open inode, not the
            # name or the live TideFS owner, still holds the shared charge.
            assert not left.packs() and not right.packs()
            assert os.fstat(pinned.fileno()).st_nlink == 0 and quota(project) == 5 * BLOCK
            (gate / 'release').touch()
            until((gate / 'retry-refused').exists, blog.read_text)
            assert quota(project) == 5 * BLOCK and not right.packs()
            exact(b, 0x32)
            pins.close()
        finally:
            (gate / 'release').touch()
        installed(right, b, 0x32)
        assert right.diskseq == seq and quota(project) == 5 * BLOCK
        exact(b, 0x32)
    assert ' retired=1 ' in alog.read_text() and ' quota_bypasses=0 error=None' in alog.read_text()
    report = blog.read_text()
    assert re.search(r'auxiliary pack reads=[1-9]\d* fallbacks=0 retired=1 ', report), report
    assert re.search(r' quota_bypasses=(?:[2-9]|[1-9]\d+) error=None', report), report
    assert not left.packs() and not right.packs() and quota(project) == 2 * BLOCK
    for v, value in ((left, 0x21), (right, 0x32)):
        with v.attached('shared-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print('PASS: shared project 8 -> 20 KiB; unlink kept 20 KiB, close restored capacity; '
          'waiting ublk device installed without write or reattach; both members reopened exact', flush=True)


def shared_inode_quota(left, right):
    project = left.project
    assert right.project == project
    trace = ROOT / 'inode-quota-creates'

    def charges(inodes, blocks):
        raw = sp.check_output([ROOT / 'quota', '--inodes', DEVICE, str(project)], text=True, timeout=10)
        assert tuple(map(int, raw.split())) == (3, inodes), raw
        assert project_charge(project) == (64, blocks * BLOCK)

    def refused():
        return sum('O_TMPFILE' in line and str(right.directory) in line and '= -1 EDQUOT' in line
                   for log in ROOT.glob(trace.name + '.*') for line in log.read_text().splitlines())

    charges(2, 2)
    with contextlib.ExitStack() as contender, contextlib.ExitStack() as pins:
        with left.attached('inode-quota', follow=True) as (a, alog):
            pack = installed(left, a, 0x21)
            pinned = pins.enter_context(pack.open('rb'))
            charges(3, 5)
            b, blog = contender.enter_context(right.attached('inode-quota', follow=True, create_trace=trace))
            seq = right.diskseq
            until(refused, blog.read_text)
            assert left.packs() == {pack} and not right.packs()
            charges(3, 5)
            exact(b, 0x32)
        # Unlink freed the name, not the inode or its storage charge.
        assert os.fstat(pinned.fileno()).st_nlink == 0
        assert not left.packs() and not right.packs()
        charges(3, 5)
        before = refused()
        until(lambda: refused() > before, blog.read_text)
        exact(b, 0x32)
        charges(3, 5)
        print('warm and after unlink: O_TMPFILE refused at 3/3 inodes with only 20/64 KiB charged', flush=True)
        pins.close()
        installed(right, b, 0x32)
        assert right.diskseq == seq
        charges(3, 5)
        exact(b, 0x32)
    assert ' retired=1 ' in alog.read_text()
    assert re.search(r'auxiliary pack reads=[1-9]\d* fallbacks=0 retired=1 ', blog.read_text()), blog.read_text()
    assert re.search(r' quota_bypasses=(?:[2-9]|[1-9]\d+) error=None', blog.read_text()), blog.read_text()
    assert not left.packs() and not right.packs()
    charges(2, 2)
    for vol, value in ((left, 0x21), (right, 0x32)):
        with vol.attached('inode-quota-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print('PASS: last close released the shared inode; same ublk device verified a pack; both members reopened exact',
          flush=True)


def layered_quota(left, right, *, strict=False):
    def limits(volume):
        if not strict:
            return {}
        return {'quota_identity': f'{volume.project}:24601',
                'quota_max_kib': '16:32' if volume is left else '40:32'}

    def charges(a, b):
        raw = sp.check_output([ROOT / 'quota', '--group', DEVICE, '24601'], text=True, timeout=10)
        assert tuple(map(int, raw.split())) == (32, (a + b) * BLOCK), raw
        assert project_charge(left.project) == (16, a * BLOCK)
        assert project_charge(right.project) == (40, b * BLOCK)

    project_gate = ROOT / 'project-edquot'
    aggregate_gate = ROOT / 'group-edquot'
    for gate in (project_gate, aggregate_gate):
        gate.mkdir()
    charges(1, 1)
    with contextlib.ExitStack() as contender, contextlib.ExitStack() as pins:
        try:
            with left.attached('layered', follow=True, gate=project_gate, **limits(left)) as (a, alog):
                old_a = installed(left, a, 0x21)
                pin_a = pins.enter_context(old_a.open('rb'))
                assert os.fstat(pin_a.fileno()).st_gid == 24601
                charges(4, 1)
                write(a, 0x43)
                until((project_gate / 'refused').exists, alog.read_text)
                # The shared group has space for an entire pack. Only the
                # left project's independent limit blocks this allocation.
                charges(4, 1)
                exact(a, 0x43)
                print('project EDQUOT: dataset 16/16 KiB, group 20/32 KiB', flush=True)
                b, blog = contender.enter_context(
                    right.attached('layered', follow=True, gate=aggregate_gate, **limits(right)))
                seq = right.diskseq
                old_b = installed(right, b, 0x32)
                pin_b = pins.enter_context(old_b.open('rb'))
                assert os.fstat(pin_b.fileno()).st_gid == 24601
                charges(4, 4)
                write(b, 0x56)
                until((aggregate_gate / 'refused').exists, blog.read_text)
                # The right project has space, but the group is exhausted.
                charges(4, 4)
                exact(b, 0x56)
                print('group EDQUOT: dataset 16/40 KiB, group 32/32 KiB', flush=True)
                (project_gate / 'release').touch()
            assert not left.packs() and os.fstat(pin_a.fileno()).st_nlink == 0
            charges(4, 4)
            (aggregate_gate / 'release').touch()
            until((aggregate_gate / 'retry-refused').exists, blog.read_text)
            assert not right.packs() and os.fstat(pin_b.fileno()).st_nlink == 0
            charges(4, 4)
            exact(b, 0x56)
            pin_a.close()
            assert right.diskseq == seq
            installed(right, b, 0x56)
            charges(1, 7)
            pin_b.close()
            charges(1, 4)
        finally:
            for gate in (project_gate, aggregate_gate):
                (gate / 'release').touch()
    assert re.search(r' quota_bypasses=[1-9]\d* ', alog.read_text()), alog.read_text()
    assert re.search(r' quota_bypasses=(?:[2-9]|[1-9]\d+) error=None', blog.read_text()), blog.read_text()
    assert not left.packs() and not right.packs()
    charges(1, 1)
    for v, value in ((left, 0x43), (right, 0x56)):
        with v.attached('layered-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print('PASS: independent project and group refusals; unlinked pack pins held both charges; '
          'release admitted a verified pack on the same ublk device; both members reopened exact', flush=True)


def hard_limits(left, right):
    original = hashlib.sha256(left.image.read_bytes()).digest()
    slots = Path('/sys/class/ublk-char')
    before = set(slots.iterdir())
    group = '24601'
    left_identity = f'21:{group}'
    right_identity = f'22:{group}'

    def set_quota(kind, *args):
        flags = ('--group',) if kind == 'group' else ()
        sp.run([ROOT / 'quota', *flags, DEVICE, *args], check=True, timeout=10)

    def refuse(ceilings, reason):
        child = sp.run([CLI, 'block', 'attach', left.target, *left.common, '--pack-follow',
                        '--pack-copy-dir', left.directory, '--pack-bytes', '12288',
                        '--pack-quota-identity', left_identity, '--pack-quota-max-kib', ceilings],
                       stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=15)
        assert child.returncode != 0 and reason in child.stdout, child.stdout
        assert set(slots.iterdir()) == before and not left.packs()
        assert hashlib.sha256(left.image.read_bytes()).digest() == original
        print(child.stdout.strip(), flush=True)

    refuse('15:32', 'hard quotas exceed declared ceilings: project 16/15 KiB, group 32/32 KiB')
    refuse('16:31', 'hard quotas exceed declared ceilings: project 16/16 KiB, group 32/31 KiB')
    set_quota('project', '21', '0')
    refuse('16:32', 'project 21 has no hard block limit')
    set_quota('project', '21', '16')
    set_quota('group', group, '0')
    refuse('16:32', f'group {group} has no hard block limit')
    set_quota('group', group, '32')
    tier = ROOT / 'tier'
    sp.run(['umount', tier], check=True, timeout=15)
    sp.run(['mount', '-t', 'ext4', '-o', 'prjquota', DEVICE, tier], check=True, timeout=15)
    try:
        raw = sp.check_output([ROOT / 'quota', '--group', DEVICE, group], text=True, timeout=10)
        assert int(raw.split()[0]) == 32, raw
        refuse('16:32', 'project and group quota enforcement must both be active')
        with left.attached('identity-only', follow=True, quota_identity=left_identity) as (disk, _):
            installed(left, disk, 0x21)
    finally:
        sp.run(['umount', tier], check=True, timeout=15)
        sp.run(['mount', '-t', 'ext4', '-o', 'grpquota,prjquota', DEVICE, tier], check=True, timeout=15)
    print('PASS: strict quota admission refused missing, disabled and excessive limits; '
          'identity-only stayed compatible', flush=True)
    layered_quota(left, right, strict=True)
    assert set(slots.iterdir()) == before


def live_hard_limits(left, right):
    control = os.environ.get('TIDEFS_TEST_ATTACH_ONLY_CEILINGS') == '1'
    policy = dict(follow=True, quota_identity='21:24601', quota_max_kib='16:32')
    slots = set(Path('/sys/class/ublk-char').iterdir())
    initial, raised = (2, 4) if HARD_INODE_LIMITS else (16, 28)

    def limit(value):
        if HARD_INODE_LIMITS:
            inode_limit(value)
        else:
            sp.run([ROOT / 'quota', DEVICE, '21', str(value)], check=True, timeout=10)
            assert project_charge(21)[0] == value

    def check_refusal(log):
        error = ('hard inode quotas exceed declared ceilings: project 4/2, group 4/4'
                 if HARD_INODE_LIMITS else
                 'hard quotas exceed declared ceilings: project 28/16 KiB, group 32/32 KiB')
        assert error in log.read_text(), log.read_text()

    def inode_limit(value, group=False):
        args = ['--group'] if group else []
        raw = sp.check_output([ROOT / 'quota', *args, '--inodes', DEVICE,
                               '24601' if group else '21', str(value)], text=True, timeout=10)
        assert int(raw.split()[0]) == value, raw

    def project_inodes():
        raw = sp.check_output([ROOT / 'quota', '--inodes', DEVICE, '21'], text=True, timeout=10)
        return tuple(map(int, raw.split()))

    if HARD_INODE_LIMITS:
        policy['quota_max_inodes'] = '2:4'
        before = hashlib.sha256(left.image.read_bytes()).digest()
        base = [CLI, 'block', 'attach', left.target, *left.common, '--pack-follow',
                '--pack-copy-dir', left.directory, '--pack-bytes', '12288',
                '--pack-quota-identity', '21:24601']
        inode_args = ['--pack-quota-max-inodes', '2:4']
        checks = [*base, '--pack-quota-max-kib', '16:32', *inode_args]

        def refuse(args, expected):
            child = sp.run(args, stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=15)
            assert child.returncode != 0 and expected in child.stdout, child.stdout
            assert set(Path('/sys/class/ublk-char').iterdir()) == slots
            assert not left.packs() and hashlib.sha256(left.image.read_bytes()).digest() == before
            print(child.stdout.strip(), flush=True)

        refuse([*base, *inode_args], '--pack-quota-max-kib')
        refuse([*base, '--pack-quota-max-kib', '16:32', '--pack-quota-max-inodes', '0:4'],
               'expected nonzero decimal inode limits')
        refuse(checks, 'project 21 has no hard inode limit')
        inode_limit(2)
        refuse(checks, 'group 24601 has no hard inode limit')
        inode_limit(8, group=True)
        refuse(checks, 'project 2/2, group 8/4')
        inode_limit(4, group=True)
        inode_limit(4)
        refuse(checks, 'project 4/2, group 4/4')
        inode_limit(2)
        fd = os.open(left.directory, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            refuse(checks, 'member storage: MemberBusy')
        finally:
            os.close(fd)
        print('PASS: missing, excessive and busy inode policy refused before ublk export', flush=True)

    staged, release = ROOT / 'quota-stage', ROOT / 'quota-release'
    with left.attached('quota-link-drift', stage_gate=staged, stage_release=release, **policy) as (a, log):
        seq = left.diskseq
        try:
            until(lambda: staged.is_file() and staged.stat().st_size != 0, log.read_text)
            assert tuple(map(int, staged.read_text().split())) == (3 * BLOCK, 3 * BLOCK)
            assert project_charge(21) == (16, 4 * BLOCK) and not left.packs()
            if HARD_INODE_LIMITS:
                assert project_inodes() == (2, 2)
            limit(raised)
        finally:
            release.touch()
        if control:
            installed(left, a, 0x21)
        else:
            until(lambda: project_charge(21) == (16 if HARD_INODE_LIMITS else 28, BLOCK), log.read_text)
            assert not left.packs()
            if HARD_INODE_LIMITS:
                assert project_inodes() == (4, 1)
        exact(a, 0x21)
        assert left.diskseq == seq
    if not control:
        check_refusal(log)
    assert project_charge(21) == (16 if HARD_INODE_LIMITS else 28, BLOCK) and not left.packs()
    limit(initial)

    trace = ROOT / 'quota-creates'
    with left.attached('quota-create-drift', create_trace=trace, **policy) as (a, log):
        old = installed(left, a, 0x21)
        seq = left.diskseq
        tasks = Path(f'/proc/{left.pid}/task')
        workers = [task for task in tasks.iterdir()
                   if (task / 'comm').read_text().strip() == 'tidefs-pack-cop']
        assert len(workers) == 1, workers
        limit(raised)
        write(a, 0x43)
        if control:
            installed(left, a, 0x43, old=old)
        else:
            until(lambda: not workers[0].exists(), log.read_text)
            assert not left.packs() - {old}
        exact(a, 0x43)
        assert left.diskseq == seq
    if not control:
        check_refusal(log)
    attempts = [line for path in ROOT.glob(trace.name + '.*') for line in path.read_text().splitlines()
                if 'O_TMPFILE' in line and str(left.directory) in line]
    # The attach-only worker can retry after changing the live root.
    if control:
        assert len(attempts) >= 2, attempts
    else:
        assert len(attempts) == 1, attempts
    assert project_charge(21) == (16 if HARD_INODE_LIMITS else 28, BLOCK) and not left.packs()
    limit(initial)
    with left.attached('quota-restored', **policy) as (a, _):
        installed(left, a, 0x43)
        assert project_charge(21) == (16, 4 * BLOCK)
    for vol, value in ((left, 0x43), (right, 0x32)):
        with vol.attached('quota-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    assert not left.packs() and not right.packs() and set(Path('/sys/class/ublk-char').iterdir()) == slots
    print(f'PASS: observed {len(attempts)} anonymous creates, '
          f'{"published" if control else "discarded"} the synced stage after quota drift, '
          'and independently reopened exact member bytes', flush=True)


def payload_sector_fault(left, right):
    mapper, loop, sectors = (os.environ[f'TIDEFS_FAULT_{key}'] for key in ('MAPPER', 'LOOP', 'SECTORS'))
    sectors = int(sectors)
    assert mapper.startswith('tfs-pack-fault-') and DEVICE.startswith('/dev/')
    target = Path('/dev/mapper', mapper)
    assert os.path.samefile(target, DEVICE)
    attached_loops = sp.check_output(['losetup', '-j', ROOT / 'tier.img'], text=True, timeout=10).splitlines()
    assert len(attached_loops) == 1 and attached_loops[0].startswith(loop + ':'), attached_loops
    major_minor = f'{os.major(os.stat(loop).st_rdev)}:{os.minor(os.stat(loop).st_rdev)}'
    linear = f'0 {sectors} linear {major_minor} 0'

    def dm(*args):
        return sp.check_output(['dmsetup', *args], text=True, timeout=10).strip()

    def load(table):
        dm('reload', mapper, '--table', table)
        dm('suspend', '--nolockfs', '--noflush', mapper)
        dm('resume', mapper)
        observed = dm('table', mapper)
        assert [line.split() for line in observed.splitlines()] == [line.split() for line in table.splitlines()], observed

    def sector(pack, block):
        assert pack.stat().st_dev == os.stat(target).st_rdev
        return int(sp.check_output([ROOT / 'frame-sector', pack, str(block * BLOCK)], text=True, timeout=10))

    trace = ROOT / 'selected-preads'

    def trace_files():
        return ROOT.glob(trace.name + '.*')

    def seen(lines, path, length, at, result):
        return any(f'<{path}>' in line and f', {length}, {at}) {result}' in line for line in lines)

    def member_payload_read(lines):
        # The healthy path still reads the member's root/catalog/map. The
        # fixture's aligned payload frames are the 4 KiB member reads.
        return any(f'<{left.image}>' in line and re.search(r', 4096, \d+\) = 4096$', line)
                   for line in lines)

    def read_new(disk, value):
        previous = {path: path.stat().st_size for path in trace_files()}
        exact(disk, value)
        lines = []
        for path in trace_files():
            with path.open('rb') as f:
                f.seek(previous.get(path, 0))
                lines.extend(f.read().decode().splitlines())
        return lines

    assert dm('table', mapper) == linear
    failure = None
    with left.attached('sector-fault', follow=True, pack_trace=trace) as (a, alog), \
            right.attached('sector-sibling', follow=True) as (b, blog):
        try:
            pack = installed(left, a, 0x21)
            sibling = installed(right, b, 0x32)
            assert pack.stat().st_size == sibling.stat().st_size == 3 * BLOCK
            assert left.image.stat().st_dev == right.image.stat().st_dev != pack.stat().st_dev
            assert pack.stat().st_dev == sibling.stat().st_dev
            failed = sector(pack, 1)
            width = BLOCK // 512
            assert width <= failed < sectors - width
            assert failed not in {sector(pack, 0), sector(pack, 2), *(sector(sibling, i) for i in range(3))}
            changed = f'0 {failed} linear {major_minor} 0\n{failed} {width} error\n'
            changed += f'{failed + width} {sectors - failed - width} linear {major_minor} {failed + width}'
            identities = pack.stat().st_ino, sibling.stat().st_ino, left.diskseq, right.diskseq
            charges = project_charge(21), project_charge(22)
            with pack.open('rb', buffering=0) as backing:
                # Keep metadata and the verified placement live, but do not let
                # cached pack contents satisfy the faulted read.
                os.posix_fadvise(backing.fileno(), BLOCK, BLOCK, os.POSIX_FADV_DONTNEED)
                try:
                    load(changed)
                    failed_reads = read_new(a, 0x21)
                    assert seen(failed_reads, pack, BLOCK, 0, '= 4096'), failed_reads
                    assert seen(failed_reads, pack, BLOCK, BLOCK, '= -1 EIO'), failed_reads
                    assert member_payload_read(failed_reads), failed_reads
                    assert seen(failed_reads, pack, BLOCK, 2 * BLOCK, '= 4096'), failed_reads
                    assert_pack_reads(sibling, b, 0x32)
                finally:
                    load(linear)
            restored = read_new(a, 0x21)
            assert (seen(restored, pack, 2 * BLOCK, 0, '= 8192') or
                    seen(restored, pack, BLOCK, BLOCK, '= 4096')), restored
            assert seen(restored, pack, BLOCK, 2 * BLOCK, '= 4096'), restored
            assert not member_payload_read(restored), restored
            assert_pack_reads(sibling, b, 0x32)
            assert (pack.stat().st_ino, sibling.stat().st_ino, left.diskseq, right.diskseq) == identities
            assert (project_charge(21), project_charge(22)) == charges
            print(f'payload EIO: eight sectors at {failed}; header intact, '
                  f'original pack and ublk device reused; charges={charges}', flush=True)
            for line in failed_reads + restored:
                if f'<{pack}>' in line or member_payload_read([line]):
                    print(line, flush=True)
        except Exception as error:
            # Close both devices normally before reporting a failed probe.
            failure = error
    if failure is not None:
        raise failure
    assert re.search(r'auxiliary pack reads=[1-9]\d* fallbacks=1 ', alog.read_text()), alog.read_text()
    assert re.search(r'auxiliary pack reads=[1-9]\d* fallbacks=0 ', blog.read_text()), blog.read_text()
    for volume, value in ((left, 0x21), (right, 0x32)):
        with volume.attached('sector-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    assert not left.packs() and not right.packs()
    print('PASS: live kernel pack payload EIO fell back to the exact member; sibling, restored tier and cold reopens exact', flush=True)


def wrong_inode_read(volume, value):
    with volume.attached('inode-substitution', follow=True) as (disk, log):
        pack = installed(volume, disk, value)
        seq = volume.diskseq
        contents = pack.read_bytes()
        inode = pack.stat().st_ino
        original = pack.with_suffix('.original')
        foreign = pack.with_suffix('.foreign')
        foreign.write_bytes(contents)
        assert foreign.stat().st_ino != inode
        pack.rename(original)
        foreign.rename(pack)
        try:
            assert pack.read_bytes() == contents and quota(volume.project) == 7 * BLOCK
            with pack_open_count(pack) as opens:
                for _ in range(8):
                    exact(disk, value)
                attempted = opens()
        finally:
            pack.rename(foreign)
            original.rename(pack)
        assert pack.stat().st_ino == inode and volume.diskseq == seq
        with pack_open_count(pack) as opens:
            exact(disk, value)
            assert opens() == 1, 'first new request did not reopen the restored receipt'
    report = log.read_text()
    match = re.search(r'auxiliary pack reads=(\d+) fallbacks=(\d+) retired=(\d+) ', report)
    assert match is not None, report
    hits, fallbacks, retired = map(int, match.groups())
    assert hits > 0 and fallbacks == 16 and retired == 1, report
    assert not volume.packs() and foreign.read_bytes() == contents
    assert quota(volume.project) == 4 * BLOCK
    with volume.attached('inode-substitution-reopen', readonly=True) as (disk, _):
        exact(disk, value)
    print(f'Wrong inode opens: {attempted}; 16 member frame fallbacks; restored inode reopened on first read', flush=True)
    expected = 16 if os.environ.get('TIDEFS_TEST_WRONG_INODE_CONTROL') == '1' else 8
    assert attempted == expected, (attempted, expected)
    print('PASS: exact ublk bytes and bounded wrong-inode opens; only the original receipt retired', flush=True)


def quota_owner(left, right):
    name = 'user.tidefs.pack-quota-owner'
    identity = '21:24601'
    owner = f'v1:{left.target.replace("/", ":")}:{identity}'.encode()
    quota_args = ('--pack-quota-identity', identity, '--pack-quota-max-kib', '20:32')
    required = ('--require-pack-quota-owner',)
    slots = Path('/sys/class/ublk-char')
    same_pool_target = left.pool + '/' + '05' * 16
    left.offline('volume', 'create', same_pool_target, '--size', '16384')

    def refuse(volume, target, directory, options, reason):
        before = hashlib.sha256(volume.image.read_bytes()).digest()
        found = set(slots.iterdir())
        files = set(directory.iterdir())
        charge = project_charge(21)
        child = sp.run([CLI, 'block', 'attach', target, *volume.common, '--pack-follow',
                        '--pack-copy-dir', directory, '--pack-bytes', '12288', *options],
                       stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=15)
        assert child.returncode != 0 and reason in child.stdout, child.stdout
        assert set(slots.iterdir()) == found and set(directory.iterdir()) == files
        assert project_charge(21) == charge and hashlib.sha256(volume.image.read_bytes()).digest() == before
        print(child.stdout.strip(), flush=True)

    denied = 'auxiliary pack quota owner mismatch'
    directory = left.directory
    refuse(left, left.target, directory, quota_args + required, 'auxiliary pack quota owner marker required')
    # Without a marker, the same IDs and limits legitimately verify even
    # when another Pool uses this directory. This is the compatibility arm.
    with right.attached('unmarked-borrow', follow=True, pack_dir=directory,
                        quota_identity=identity, quota_max_kib='20:32') as (disk, _):
        pack = until(lambda: next(iter(left.packs()), None), lambda: 'no pack in unmarked directory')
        assert_pack_reads(pack, disk, 0x32)
    assert not left.packs() and project_charge(21) == (20, BLOCK)

    os.setxattr(directory, name, owner, flags=os.XATTR_CREATE)
    assert project_charge(21) == (20, 2 * BLOCK), project_charge(21)
    with left.attached('marked-owner', follow=True, quota_identity=identity,
                       quota_max_kib='20:32', require_quota_owner=True) as (disk, _):
        installed(left, disk, 0x21)
        assert project_charge(21) == (20, 5 * BLOCK), project_charge(21)
    assert not left.packs() and os.getxattr(directory, name) == owner
    refuse(right, right.target, directory, quota_args + required, denied)
    refuse(right, right.target, directory, quota_args, denied)
    refuse(left, same_pool_target, directory, quota_args, denied)
    refuse(left, left.target, directory, (), denied)
    refuse(left, left.target, directory, ('--pack-quota-identity', '22:24601'), denied)
    os.setxattr(directory, name, b'x' * 97, flags=os.XATTR_REPLACE)
    refuse(left, left.target, directory, quota_args, 'cannot read auxiliary pack quota owner')
    os.setxattr(directory, name, b'v2:' + owner[3:], flags=os.XATTR_REPLACE)
    refuse(left, left.target, directory, quota_args, denied)
    os.setxattr(directory, name, owner, flags=os.XATTR_REPLACE)

    # Moving the directory inode does not remove its owner. A new inode
    # created at the original path does not satisfy strict admission.
    moved = directory.with_name('moved')
    inode = directory.stat().st_ino
    directory.rename(moved)
    directory.mkdir(mode=0o700)
    try:
        refuse(left, left.target, directory, quota_args + required, 'auxiliary pack quota owner marker required')
        refuse(right, right.target, moved, quota_args, denied)
        assert moved.stat().st_ino == inode and os.getxattr(moved, name) == owner
        with left.attached('marked-renamed', follow=True, pack_dir=moved, quota_identity=identity,
                           quota_max_kib='20:32', require_quota_owner=True) as (disk, _):
            pack = until(lambda: next(iter(moved.glob('*.tpack')), None), lambda: 'no pack after directory rename')
            assert_pack_reads(pack, disk, 0x21)
    finally:
        directory.rmdir()
        moved.rename(directory)
    for volume, value in ((left, 0x21), (right, 0x32)):
        with volume.attached('quota-owner-cold', readonly=True) as (disk, _):
            exact(disk, value)
    print('PASS: marked directory followed the inode, refused other Pool and volume, '
          'and kept both members exact on reopen', flush=True)


def live_quota_owner(left, right):
    marker = 'user.tidefs.pack-quota-owner'
    owner = f'v1:{left.target.replace("/", ":")}:21:24601'.encode()
    foreign = f'v1:{right.target.replace("/", ":")}:21:24601'.encode()
    unmarked = UNMARKED_QUOTA_OWNER
    control = os.environ.get('TIDEFS_TEST_ATTACH_ONLY_OWNER') == '1'
    limit = '20:32'
    slots = set(Path('/sys/class/ublk-char').iterdir())
    denied = 'auxiliary pack quota owner mismatch'
    strict = dict(quota_identity='21:24601', quota_max_kib=limit)
    policy = dict(follow=True, **({} if LEGACY_QUOTA_OWNER else strict))
    if not unmarked:
        os.setxattr(left.directory, marker, owner, flags=os.XATTR_CREATE)
    before_stage = BLOCK if unmarked else 2 * BLOCK
    assert project_charge(21) == (20, before_stage)

    staged, release = ROOT / 'owner-stage', ROOT / 'owner-release'
    with left.attached('owner-link-drift', require_quota_owner=not unmarked,
                       stage_gate=staged, stage_release=release, **policy) as (a, log):
        seq = left.diskseq
        try:
            until(lambda: staged.is_file() and staged.stat().st_size != 0, log.read_text)
            assert tuple(map(int, staged.read_text().split())) == (3 * BLOCK, 3 * BLOCK)
            assert project_charge(21) == (20, before_stage + 3 * BLOCK) and not left.packs()
            os.setxattr(left.directory, marker, foreign,
                        flags=os.XATTR_CREATE if unmarked else os.XATTR_REPLACE)
            assert project_charge(21) == (20, 5 * BLOCK)
        finally:
            release.touch()
        if control:
            installed(left, a, 0x21)
        else:
            until(lambda: project_charge(21) == (20, 2 * BLOCK), log.read_text)
            assert not left.packs()
        exact(a, 0x21)
        assert left.diskseq == seq
    if not control:
        assert denied in log.read_text(), log.read_text()
    assert not left.packs() and os.getxattr(left.directory, marker) == foreign
    if unmarked:
        quota_args = [] if LEGACY_QUOTA_OWNER else ['--pack-quota-identity', '21:24601',
                                                    '--pack-quota-max-kib', limit]
        refused = sp.run([CLI, 'block', 'attach', left.target, *left.common, '--pack-follow',
                          '--pack-copy-dir', left.directory, '--pack-bytes', '12288',
                          *quota_args],
                         stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=15)
        assert refused.returncode != 0 and denied in refused.stdout, refused.stdout
        assert set(Path('/sys/class/ublk-char').iterdir()) == slots
        os.removexattr(left.directory, marker)
    else:
        os.setxattr(left.directory, marker, owner, flags=os.XATTR_REPLACE)

    # The second arm changes the admitted marker state before staging.
    trace = ROOT / 'owner-creates'

    def creates():
        return [line for path in ROOT.glob(trace.name + '.*') for line in path.read_text().splitlines()
                if 'O_TMPFILE' in line and str(left.directory) in line]

    with left.attached('owner-create-drift', create_trace=trace, **policy) as (a, log):
        old = installed(left, a, 0x21)
        seq = left.diskseq
        tasks = Path(f'/proc/{left.pid}/task')
        workers = [task for task in tasks.iterdir()
                   if (task / 'comm').read_text().strip() == 'tidefs-pack-cop']
        assert len(workers) == 1, workers
        before = len(creates())
        assert before > 0, 'trace missed the initial pack creation'
        if unmarked:
            os.setxattr(left.directory, marker, foreign, flags=os.XATTR_CREATE)
        else:
            os.removexattr(left.directory, marker)
        before_detach = project_charge(21)
        write(a, 0x43)
        if control:
            installed(left, a, 0x43, old=old)
        else:
            until(lambda: not workers[0].exists(), log.read_text)
            assert not left.packs() - {old}
        exact(a, 0x43)
        assert left.diskseq == seq
    if not control:
        assert denied in log.read_text(), log.read_text()
    new_attempts = creates()[before:]
    if control:
        assert new_attempts, 'attach-only control did not attempt a new pack'
    else:
        assert not new_attempts, new_attempts
    if control:
        assert not left.packs()
    else:
        assert left.packs() == {old} and project_charge(21) == before_detach
        assert 'auxiliary pack detach retirement stopped:' in log.read_text()
    if unmarked:
        os.removexattr(left.directory, marker)
    # This fixture owns the old pack. Restore the original admission before
    # removing it explicitly; a fresh worker does not claim an existing name.
    if not unmarked:
        os.setxattr(left.directory, marker, owner, flags=os.XATTR_CREATE)
    if not control:
        old.unlink()
    if unmarked:
        os.setxattr(left.directory, marker, owner, flags=os.XATTR_CREATE)
    with left.attached('owner-restored', follow=True, require_quota_owner=True, **strict) as (a, _):
        installed(left, a, 0x43)
        assert project_charge(21) == (20, 5 * BLOCK)
    for vol, value in ((left, 0x43), (right, 0x32)):
        with vol.attached('owner-drift-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    assert not left.packs() and not right.packs() and set(Path('/sys/class/ublk-char').iterdir()) == slots
    print(f'PASS: observed {len(new_attempts)} anonymous creates after marker change, '
          f'{"published" if control else "discarded"} the synced stage after marker drift, '
          'and independently reopened exact member bytes', flush=True)


def receipt_quota_owner(left, right):
    marker = 'user.tidefs.pack-quota-owner'
    owner = f'v1:{left.target.replace("/", ":")}:21:24601'.encode()
    foreign = f'v1:{right.target.replace("/", ":")}:21:24601'.encode()
    policy = dict(follow=True, quota_identity='21:24601', quota_max_kib='20:48',
                  require_quota_owner=True)
    os.setxattr(left.directory, marker, owner, flags=os.XATTR_CREATE)
    before = project_charge(21)
    gate = ROOT / 'receipt-owner'
    gate.mkdir()
    with right.attached('receipt-owner-neighbor', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with left.attached('receipt-owner-drift', link_sync_gate=gate, keep_link_sync=True,
                           **policy) as (a, log):
            seq_a = left.diskseq
            try:
                until(lambda: (gate / 'entered').exists() and (gate / 'entered').stat().st_size == 1,
                      log.read_text)
                pack, = left.packs()
                inode, payload = pack.stat().st_ino, pack.read_bytes()
                charged = project_charge(21)
                assert charged == (before[0], before[1] + len(payload))
                os.setxattr(left.directory, marker, foreign, flags=os.XATTR_REPLACE)
                assert project_charge(21) == charged
                # After the seal readback, repeated direct reads would open
                # an installed placement. Keep the watch on the exact inode.
                with pack_open_count(pack) as opens:
                    (gate / 'release').touch()
                    until(lambda: opens() >= 1, log.read_text)
                    for _ in range(20):
                        exact(a, 0x21)
                        time.sleep(0.025)
                    observed = opens()
            finally:
                (gate / 'release').touch()
            assert left.diskseq == seq_a
        report = log.read_text()
        print(report, end='', flush=True)
        assert 'shutdown phase: backend flush complete' in report
        assert left.packs() == {pack} and pack.stat().st_ino == inode and pack.read_bytes() == payload
        assert project_charge(21) == charged and os.getxattr(left.directory, marker) == foreign
        print(f'RECEIPT-OWNER opens={observed} charge={charged}', flush=True)
        assert 'auxiliary pack reads=0 ' in report and ' retired=0 ' in report, report
        assert 'error=Some("member I/O: auxiliary pack quota owner mismatch:' in report, report
        assert_pack_reads(sibling, b, 0x32)
        assert right.diskseq == seq_b
        with left.attached('receipt-owner-reopen', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, BLOCK)
    with right.attached('receipt-neighbor-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print('PASS: changed marker refused the receipt, preserved its charge, and reopened both members exact', flush=True)


def receipt_quota_change(left, right, *, change_charge):
    control_flag = ('TIDEFS_TEST_RECEIPT_CHARGE_CONTROL' if change_charge
                    else 'TIDEFS_TEST_INSTALL_CEILING_CONTROL')
    control = os.environ.get(control_flag) == '1'
    policy = dict(follow=True, quota_identity='21:24601', quota_max_kib='20:48')
    before = project_charge(21)
    foreign = 24602

    def foreign_charge():
        raw = sp.check_output([ROOT / 'quota', '--group', DEVICE, str(foreign)], text=True, timeout=10)
        return tuple(map(int, raw.split()))

    if change_charge:
        sp.run([ROOT / 'quota', '--group', DEVICE, str(foreign), '16'], check=True, timeout=10)
        assert foreign_charge() == (16, 0)
    gate = ROOT / 'receipt-limit'
    gate.mkdir()
    with right.attached('receipt-limit-neighbor', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with left.attached('receipt-limit-drift', link_sync_gate=gate, keep_link_sync=True,
                           **policy) as (a, log):
            seq_a = left.diskseq
            try:
                until(lambda: (gate / 'entered').exists() and (gate / 'entered').stat().st_size == 1,
                      log.read_text)
                pack, = left.packs()
                inode, payload = pack.stat().st_ino, pack.read_bytes()
                charged = project_charge(21)
                assert charged == (before[0], before[1] + len(payload))
                if change_charge:
                    assert pack.stat().st_gid == left.directory.stat().st_gid == 24601
                    os.chown(pack, -1, foreign)
                    assert pack.stat().st_gid == foreign and left.directory.stat().st_gid == 24601
                    assert foreign_charge() == (16, len(payload))
                    limit = 20
                else:
                    sp.run([ROOT / 'quota', DEVICE, '21', '28'], check=True, timeout=10)
                    limit = 28
                assert project_charge(21) == (limit, charged[1])
                with pack_open_count(pack) as opens:
                    (gate / 'release').touch()
                    until(lambda: opens() >= 1, log.read_text)
                    for _ in range(20):
                        exact(a, 0x21)
                        time.sleep(0.025)
                    observed = opens()
            finally:
                (gate / 'release').touch()
            assert left.diskseq == seq_a
            assert left.packs() == {pack} and pack.stat().st_ino == inode
            assert pack.read_bytes() == payload and project_charge(21) == (limit, charged[1])
            if change_charge:
                assert foreign_charge() == (16, len(payload))
        report = log.read_text()
        print(report, end='', flush=True)
        assert 'shutdown phase: backend flush complete' in report
        assert not left.packs() and project_charge(21) == (limit, before[1])
        if change_charge:
            assert foreign_charge() == (16, 0)
        print(f'RECEIPT-LIMIT opens={observed} live_bytes={charged[1]} detached_bytes={before[1]}', flush=True)
        if control:
            assert observed > 1 and 'auxiliary pack reads=0 ' not in report, report
        else:
            assert observed == 1, observed
            assert 'auxiliary pack reads=0 ' in report and ' retired=1 ' in report, report
            if change_charge:
                assert 'auxiliary pack quota identity mismatch' in report and ' got project 21 and group 24602' in report, report
            else:
                assert 'error=Some("member I/O: auxiliary pack hard quotas exceed declared ceilings: project 28/20 KiB, group 48/48 KiB")' in report, report
        assert_pack_reads(sibling, b, 0x32)
        assert right.diskseq == seq_b
        with left.attached('receipt-limit-reopen', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, BLOCK)
    with right.attached('receipt-limit-neighbor-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    fault = 'changed group charge' if change_charge else 'raised hard quota'
    print(f'PASS: {fault}: {"published" if control else "refused"} the linked pack and reopened both members exact', flush=True)


def install_pack_charge(left, right):
    control = os.environ.get('TIDEFS_TEST_INSTALL_PACK_CHARGE_CONTROL') == '1'
    base = project_charge(21)
    foreign = 24602
    gate = ROOT / 'second-link'
    gate.mkdir()

    def foreign_charge():
        raw = sp.check_output([ROOT / 'quota', '--group', DEVICE, str(foreign)], text=True, timeout=10)
        return tuple(map(int, raw.split()))

    sp.run([ROOT / 'quota', '--group', DEVICE, str(foreign), '16'], check=True, timeout=10)
    assert foreign_charge() == (16, 0)
    with right.attached('install-charge-sibling', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with left.attached('install-charge-drift', follow=True, link_sync_gate=gate,
                           keep_link_sync=True, two_linked_packs=True,
                           quota_identity='21:24601', quota_max_kib='40:48',
                           pack_bytes=2 * BLOCK) as (a, log):
            seq_a = left.diskseq
            try:
                until(lambda: (gate / 'entered').exists() and (gate / 'entered').stat().st_size == 1,
                      log.read_text)
                packs = sorted(left.packs())
                assert len(packs) == 2, packs
                pinned = {p: (p.stat().st_ino, p.read_bytes()) for p in packs}
                # The single write spans canonical ordinals 0 and 1.
                by_ordinal = {int.from_bytes(data[BLOCK + 40:BLOCK + 48], 'little'): path
                              for path, (_, data) in pinned.items()}
                assert set(by_ordinal) == {0, 1}, by_ordinal
                first, current = by_ordinal[0], by_ordinal[1]
                assert project_charge(21) == (base[0], base[1] + sum(len(data) for _, data in pinned.values()))
                assert all(p.stat().st_gid == left.directory.stat().st_gid == 24601 for p in packs)
                os.chown(first, -1, foreign)
                assert foreign_charge() == (16, len(pinned[first][1]))
                with pack_open_count(first) as first_opens, pack_open_count(current) as current_opens:
                    (gate / 'release').touch()
                    until(lambda: current_opens() >= 1, log.read_text)
                    for _ in range(20):
                        exact(a, 0x21)
                        time.sleep(0.025)
                    reads = first_opens(), current_opens()
            finally:
                (gate / 'release').touch()
            assert left.diskseq == seq_a and left.packs() == set(pinned)
            assert all((p.stat().st_ino, p.read_bytes()) == pair for p, pair in pinned.items())
            assert foreign_charge() == (16, len(pinned[first][1]))
        report = log.read_text()
        print(report, end='', flush=True)
        assert 'shutdown phase: backend flush complete' in report
        assert not left.packs() and project_charge(21) == base and foreign_charge() == (16, 0)
        if control:
            assert reads[0] > 0 and reads[1] > 1 and 'auxiliary pack reads=0 ' not in report, (reads, report)
        else:
            assert reads == (0, 1), reads
            assert 'auxiliary pack reads=0 ' in report and ' retired=2 ' in report, report
            assert 'auxiliary pack quota identity mismatch' in report and ' got project 21 and group 24602' in report, report
        assert_pack_reads(sibling, b, 0x32)
        assert right.diskseq == seq_b
        with left.attached('install-charge-reopen', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, BLOCK)
    with right.attached('install-charge-sibling-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print(f'PASS: install charge: {"published" if control else "refused"} the placement; '
          f'opens={reads}, both members reopened exact', flush=True)


def retire_quota_owner(left, right, *, change_charge=False):
    marker = 'user.tidefs.pack-quota-owner'
    owner = f'v1:{left.target.replace("/", ":")}:21:24601'.encode()
    foreign = f'v1:{right.target.replace("/", ":")}:21:24601'.encode()
    control = change_charge and os.environ.get('TIDEFS_TEST_RETIRE_CHARGE_CONTROL') == '1'
    foreign_group = 24602

    def group_charge():
        raw = sp.check_output([ROOT / 'quota', '--group', DEVICE, str(foreign_group)],
                              text=True, timeout=10)
        return tuple(map(int, raw.split()))

    if change_charge:
        sp.run([ROOT / 'quota', '--group', DEVICE, str(foreign_group), '16'], check=True, timeout=10)
        assert group_charge() == (16, 0)
    policy = dict(follow=True, quota_identity='21:24601', quota_max_kib='20:48',
                  require_quota_owner=True)
    os.setxattr(left.directory, marker, owner, flags=os.XATTR_CREATE)
    before = project_charge(21)
    with right.attached('retire-owner-neighbor', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq = right.diskseq
        with left.attached('retire-owner-drift', **policy) as (a, log):
            pack = installed(left, a, 0x21)
            inode, payload = pack.stat().st_ino, pack.read_bytes()
            charged = project_charge(21)
            assert charged == (before[0], before[1] + len(payload))
            if change_charge:
                os.chown(pack, -1, foreign_group)
                assert group_charge() == (16, len(payload))
                assert pack.stat().st_gid == foreign_group and left.directory.stat().st_gid == 24601
            else:
                os.setxattr(left.directory, marker, foreign, flags=os.XATTR_REPLACE)
            assert project_charge(21) == charged
            exact(a, 0x21)
        report = log.read_text()
        print(report, end='', flush=True)
        assert 'shutdown phase: backend flush complete' in report
        retained = pack.exists()
        expected_marker = owner if change_charge else foreign
        assert os.getxattr(left.directory, marker) == expected_marker
        print(f'OWNER-RETIRE retained={retained} charge={project_charge(21)}', flush=True)
        if control:
            assert not retained and not left.packs() and ' retired=1 ' in report
            assert project_charge(21) == before and group_charge() == (16, 0)
        else:
            assert retained, 'previous owner unlinked a pack after the quota contract changed'
            assert left.packs() == {pack} and pack.stat().st_ino == inode and pack.read_bytes() == payload
            assert project_charge(21) == charged
            assert 'auxiliary pack detach retirement stopped:' in report and ' retired=0 ' in report
            if change_charge:
                assert 'auxiliary pack quota identity mismatch' in report
                assert group_charge() == (16, len(payload)) and pack.stat().st_gid == foreign_group
            else:
                assert 'auxiliary pack quota owner mismatch' in report
        assert_pack_reads(sibling, b, 0x32)
        assert right.diskseq == seq
        with left.attached('retire-owner-reopen', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, BLOCK)
    with right.attached('retire-neighbor-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print(f'PASS: {"old build unlinked" if control else "retained exact"} pack after quota drift; '
          'sibling stayed warm and both volumes reopened exact', flush=True)


def stage_quota_identity(left, right):
    marker = 'user.tidefs.pack-quota-owner'
    group, foreign = 24601, 24602
    owner = f'v1:{left.target.replace("/", ":")}:21:{group}'.encode()
    os.setxattr(left.directory, marker, owner, flags=os.XATTR_CREATE)
    policy = dict(follow=True, quota_identity=f'21:{group}', quota_max_kib='20:32',
                  require_quota_owner=True)
    control = os.environ.get('TIDEFS_TEST_CREATE_ONLY_STAGE_ID') == '1'

    def charge(id):
        raw = sp.check_output([ROOT / 'quota', '--group', DEVICE, str(id)], text=True, timeout=10)
        return tuple(map(int, raw.split()))

    sp.run([ROOT / 'quota', '--group', DEVICE, str(foreign), '16'], check=True, timeout=10)
    base = charge(group)[1]
    assert charge(foreign) == (16, 0) and project_charge(21) == (20, 2 * BLOCK)
    gate, release = ROOT / 'identity-stage', ROOT / 'identity-release'
    with left.attached('stage-identity', stage_gate=gate, stage_release=release, **policy) as (disk, log):
        seq = left.diskseq
        try:
            until(lambda: gate.is_file() and gate.stat().st_size != 0, log.read_text)
            assert tuple(map(int, gate.read_text().split())) == (3 * BLOCK, 3 * BLOCK)
            assert charge(group) == (32, base + 3 * BLOCK) and not left.packs()
            # The worker is stopped after the actual sync. Locate its only
            # open file on this new auxiliary directory and change that inode.
            stage, = (fd for fd in Path(f'/proc/{left.pid}/fd').iterdir()
                      if os.path.realpath(fd).startswith(str(left.directory) + '/'))
            saved = stage.stat()
            assert saved.st_nlink == 0 and saved.st_gid == group
            os.chown(stage, -1, foreign)
            assert stage.stat().st_ino == saved.st_ino and stage.stat().st_gid == foreign
            assert charge(group) == (32, base) and charge(foreign) == (16, 3 * BLOCK)
            assert project_charge(21) == (20, 5 * BLOCK)
            assert os.getxattr(left.directory, marker) == owner and left.directory.stat().st_gid == group
            exact(disk, 0x21)
        finally:
            release.touch()

        if control:
            pack = installed(left, disk, 0x21)
            assert pack.stat().st_ino == saved.st_ino and pack.stat().st_gid == foreign
            assert charge(foreign) == (16, 3 * BLOCK)
        else:
            until(lambda: charge(foreign) == (16, 0), log.read_text)
            assert not left.packs() and project_charge(21) == (20, 2 * BLOCK)
        exact(disk, 0x21)
        assert left.diskseq == seq

    report = log.read_text()
    if not control:
        assert 'auxiliary pack quota identity mismatch' in report and ' got project 21 and group 24602' in report, report
        assert 'auxiliary pack reads=0 ' in report, report
    assert not left.packs() and charge(group) == (32, base) and charge(foreign) == (16, 0)
    with left.attached('stage-identity-restored', **policy) as (disk, _):
        pack = installed(left, disk, 0x21)
        assert pack.stat().st_gid == group and charge(group) == (32, base + 3 * BLOCK)
    for vol, value in ((left, 0x21), (right, 0x32)):
        with vol.attached('stage-identity-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print(f'PASS: group charge moved after sync; {"published" if control else "discarded"} the same inode, '
          'and a fresh attachment used the configured group with exact bytes', flush=True)


def quota_identity(left, right):
    original = hashlib.sha256(left.image.read_bytes()).digest()
    control = Path('/sys/class/ublk-char')
    before = set(control.iterdir())

    def refuse(path, identity):
        check = sp.run([CLI, 'block', 'attach', left.target, *left.common, '--pack-follow',
                        '--pack-copy-dir', path, '--pack-bytes', '12288', '--pack-quota-identity', identity],
                       stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=15)
        assert check.returncode != 0 and 'auxiliary pack quota identity mismatch' in check.stdout, check.stdout
        assert 'carrier: serving' not in check.stdout and set(control.iterdir()) == before
        assert hashlib.sha256(left.image.read_bytes()).digest() == original
        print(check.stdout, end='', flush=True)

    refuse(right.directory, '21:24601')
    refuse(left.directory, '21:24602')
    sp.run(['chmod', 'g-s', left.directory], check=True, timeout=10)
    try:
        refuse(left.directory, '21:24601')
    finally:
        sp.run(['chmod', 'g+s', left.directory], check=True, timeout=10)
    assert not left.packs() and not right.packs()
    assert project_charge(left.project) == (16, BLOCK) and project_charge(right.project) == (40, BLOCK)

    staged, release = ROOT / 'identity-stage', ROOT / 'identity-release'
    with right.attached('identity-sibling', follow=True, quota_identity='22:24601') as (b, _):
        other = installed(right, b, 0x32)
        seq_b = right.diskseq
        with left.attached('identity-drift', follow=True, quota_identity='21:24601',
                           stage_gate=staged, stage_release=release) as (a, log):
            seq_a = left.diskseq
            try:
                until(lambda: staged.is_file() and staged.stat().st_size != 0, log.read_text)
                assert tuple(map(int, staged.read_text().split())) == (3 * BLOCK, 3 * BLOCK)
                assert project_charge(left.project) == (16, 4 * BLOCK) and not left.packs()
                sp.run(['chmod', 'g-s', left.directory], check=True, timeout=10)
            finally:
                release.touch()
            until(lambda: project_charge(left.project) == (16, BLOCK), log.read_text)
            assert not left.packs()
            exact(a, 0x21)
            write(a, 0x43)
            exact(a, 0x43)
            assert left.diskseq == seq_a and not left.packs()
            assert_pack_reads(other, b, 0x32)
            assert right.diskseq == seq_b
        assert 'auxiliary pack quota identity mismatch' in log.read_text(), log.read_text()
        sp.run(['chmod', 'g+s', left.directory], check=True, timeout=10)
        with left.attached('identity-restored', follow=True, quota_identity='21:24601') as (a, _):
            restored = installed(left, a, 0x43)
            assert restored.stat().st_gid == 24601 and project_charge(left.project) == (16, 4 * BLOCK)
        assert_pack_reads(other, b, 0x32)
    for v, value in ((left, 0x43), (right, 0x32)):
        with v.attached('identity-reopen', readonly=True) as (disk, _):
            exact(disk, value)
        assert not v.packs() and quota(v.project) == BLOCK
    print('PASS: quota identity rejected before export and before linking; '
          'both devices and cold members returned exact bytes', flush=True)


def contract_shared_project(left, right):
    project = left.project
    gate = ROOT / 'contract-edquot'
    gate.mkdir()
    assert right.project == project and project_charge(project) == (32, 2 * BLOCK)
    with right.attached('contract', follow=True, gate=gate) as (b, blog), contextlib.ExitStack() as pins:
        old_b = installed(right, b, 0x32)
        seq = right.diskseq
        try:
            with left.attached('contract', follow=True) as (a, alog):
                old_a = installed(left, a, 0x21)
                pin = pins.enter_context(old_a.open('rb'))
                assert project_charge(project) == (32, 8 * BLOCK)
                set_limit(project, 20)
                # The lower limit refuses growth; it does not confiscate
                # existing allocations or invalidate either verified pack.
                assert project_charge(project) == (20, 8 * BLOCK)
                assert_pack_reads(old_a, a, 0x21)
                assert_pack_reads(old_b, b, 0x32)
                write(b, 0x56)
                until((gate / 'refused').exists, blog.read_text)
                assert project_charge(project) == (20, 8 * BLOCK)
                assert left.packs() == {old_a} and right.packs() == {old_b}
                exact(b, 0x56)
                assert_pack_reads(old_a, a, 0x21)
            assert not left.packs() and right.packs() == {old_b}
            assert os.fstat(pin.fileno()).st_nlink == 0
            assert project_charge(project) == (20, 8 * BLOCK)
            (gate / 'release').touch()
            until((gate / 'retry-refused').exists, blog.read_text)
            assert not right.packs() and quota(project) == 5 * BLOCK
            exact(b, 0x56)
            pins.close()
        finally:
            (gate / 'release').touch()
        installed(right, b, 0x56)
        assert right.diskseq == seq and project_charge(project) == (20, 5 * BLOCK)
    report = blog.read_text()
    assert ' retired=2 ' in report and re.search(r' quota_bypasses=(?:[2-9]|[1-9]\d+) error=None', report), report
    assert ' retired=1 ' in alog.read_text() and ' quota_bypasses=0 error=None' in alog.read_text()
    assert not left.packs() and not right.packs() and project_charge(project) == (20, 2 * BLOCK)
    for v, value in ((left, 0x21), (right, 0x56)):
        with v.attached('contract-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print(alog.read_text(), report, sep='', end='', flush=True)
    print('PASS: contracted 32 -> 20 KiB; live packs stayed readable, unlink held the charge, '
          'EDQUOT delayed replacement until final close, and both members reopened exact', flush=True)


@contextlib.contextmanager
def watch_syscall_error(tid, syscall, error):
    # Private tracefs ring; never put the owner under ptrace here.
    trace = Path('/sys/kernel/tracing/instances') / f'tidefs-{syscall}-{os.getpid()}'
    trace.mkdir()
    active = trace / 'tracing_on'
    try:
        event = trace / f'events/syscalls/sys_exit_{syscall}'
        active.write_text('0')
        (event / 'filter').write_text(f'common_pid == {tid} && ret == {-error}')
        (event / 'enable').write_text('1')
        active.write_text('1')
        pattern = re.compile(rf': sys_(?:exit_{syscall}:|{syscall} ->)')
        yield lambda: len(pattern.findall((trace / 'trace').read_text()))
    finally:
        active.write_text('0')
        trace.rmdir()


def pack_thread(pid):
    tasks = Path(f'/proc/{pid}/task')
    tids = [tid.name for tid in tasks.iterdir()
            if (tid / 'comm').read_text().strip() == 'tidefs-pack-cop']
    assert len(tids) == 1, 'expected one live pack-copy thread'
    return tids[0]


def interrupted_wait(left, right):
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    with right.attached('wait-sibling', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with versity_gateway(INTERRUPT_S3) as (mirror, remote), left.attached(
            'interrupted-wait', follow=True, mirror=mirror, crash=True, interrupt_wait=True,
        ) as (a, log), watch_syscall_error(left.pid, 'io_uring_enter', errno.EINTR) as interruptions:
            old = installed(left, a, 0x21)
            if remote is not None:
                mirrored_bytes(remote / old.name, old.read_bytes())
            seq_a = left.diskseq

            def drive_signal(count):
                if interruptions() >= count:
                    return True
                os.kill(left.pid, signal.SIGUSR2)
                return False

            for count in range(1, 4):
                until(lambda: drive_signal(count), log.read_text)
                print(f'kernel reported ublk io_uring_enter EINTR #{count}', flush=True)
                exact(a, 0x21)
            write(a, 0x56)
            successor = installed(left, a, 0x56, old)
            assert left.packs() == {successor} and quota(left.project) == 4 * BLOCK
            if remote is not None:
                mirrored_bytes(remote / successor.name, successor.read_bytes())
                assert {p.name for p in remote.glob('*.tpack')} == {old.name, successor.name}
            assert left.diskseq == seq_a
        assert_pack_reads(sibling, b, 0x32)
        assert right.diskseq == seq_b
        with left.attached('wait-cold', readonly=True) as (a, _):
            exact(a, 0x56)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('wait-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
    print('PASS: interrupted ublk wait preserved the attachment, pack reuse and cold live/snapshot bytes',
          flush=True)


def mirror_verified_payload(left, right):
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    gate = ROOT / 'mirror-read'
    gate.mkdir()
    with right.attached('payload-sibling') as (b, _):
        seq_b = right.diskseq
        with versity_gateway(True) as (mirror, remote), left.attached(
            'payload-follow', follow=True, mirror=mirror, crash=True, mirror_read_gate=gate,
        ) as (a, log):
            seq_a = left.diskseq
            until((gate / 'entered').exists, log.read_text)
            old, = left.packs()
            original = old.read_bytes()
            assert len(original) == 3 * BLOCK and not list(remote.glob('*.tpack'))
            with old.open('r+b') as media:
                where = BLOCK + 64
                def change(byte):
                    assert os.pwrite(media.fileno(), bytes([byte]), where) == 1
                    os.fsync(media.fileno())
                change(original[where] ^ 1)
                try:
                    assert old.read_bytes() != original
                    exact(a, 0x21)
                    exact(b, 0x32)
                    print('changed the auxiliary inode after its upload read', flush=True)
                    (gate / 'release').touch()
                    mirrored_bytes(remote / old.name, original)
                    assert old.read_bytes() != original
                finally:
                    change(original[where])
                    (gate / 'release').touch()
            assert_pack_reads(old, a, 0x21)
            write(a, 0x56)
            successor = installed(left, a, 0x56, old)
            assert left.packs() == {successor} and quota(left.project) == 4 * BLOCK
            mirrored_bytes(remote / successor.name, successor.read_bytes())
            assert (remote / old.name).read_bytes() == original
            assert {p.name for p in remote.glob('*.tpack')} == {old.name, successor.name}
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
        assert left.packs() == {successor}, 'the owner must be killed, not drained'
        with left.attached('payload-cold', readonly=True) as (a, _):
            exact(a, 0x56)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('payload-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
        exact(b, 0x32)
        assert right.diskseq == seq_b
    print('PASS: S3 received the verified bytes, not a second read of the damaged inode', flush=True)


def readonly_prefix(left, right):
    def remount(access):
        sp.run(['mount', '-o', f'remount,{access}', ROOT / 'tier'], check=True, timeout=15)

    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    gate = ROOT / 'prefix-link-sync'
    gate.mkdir()
    marker = gate / 'entered'
    with right.attached('prefix-sibling') as (b, _):
        seq_b = right.diskseq
        with versity_gateway(PREFIX_S3) as (mirror, remote), left.attached(
            'prefix-follow', follow=True, mirror=mirror, crash=True,
            link_sync_gate=gate, keep_link_sync=True,
        ) as (a, log), watch_syscall_error(pack_thread(left.pid), 'openat', errno.EROFS) as refused:
            seq_a = left.diskseq
            until(lambda: marker.is_file() and marker.stat().st_size == 1, log.read_text)
            first, = left.packs()
            kept = first.read_bytes()
            inode = first.stat().st_ino
            assert quota(left.project) == 4 * BLOCK
            with first.open('rb') as pin:
                remount('ro')
                try:
                    (gate / 'release').touch()
                    until(lambda: refused() >= 1, log.read_text)
                    print('kernel refused the second pack create after the first was sealed', flush=True)
                    exact(a, 0x21)
                    exact(a, 0x42, 2 * BLOCK)
                    until(lambda: refused() >= 2,
                          lambda: f'follow stopped at the staged prefix ({refused()} refusals)')
                    assert left.packs() == {first} and first.read_bytes() == kept
                    if remote is not None:
                        assert not list(remote.glob('*.tpack'))
                    if PREFIX_STALE:
                        with watch_syscall_error(pack_thread(left.pid), 'unlinkat', errno.EROFS) as unlinks:
                            write(a, 0x56)
                            until(lambda: unlinks() >= 1,
                                  lambda: 'a newer root did not invalidate the deferred prefix')
                        assert left.packs() == {first}
                        assert not list(remote.glob('*.tpack'))
                    exact(b, 0x32)
                finally:
                    remount('rw')
                if PREFIX_STALE:
                    until(lambda: not first.exists(), log.read_text)
                    assert os.fstat(pin.fileno()).st_nlink == 0
            until(lambda: len(left.packs()) == 2, log.read_text)
            assert quota(left.project) == 7 * BLOCK
            if PREFIX_STALE:
                assert first not in left.packs()
            else:
                assert first.stat().st_ino == inode and first.read_bytes() == kept
            expected = 0x56 if PREFIX_STALE else 0x21
            head = pack_at(left, expected)
            tail, = left.packs() - {head}
            assert_pack_reads(head, a, expected)
            assert_pack_reads(tail, a, 0x42, 2 * BLOCK)
            if remote is not None:
                for pack in left.packs():
                    mirrored_bytes(remote / pack.name, pack.read_bytes())
                assert {p.name for p in remote.glob('*.tpack')} == {p.name for p in left.packs()}
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
        with left.attached('prefix-cold', readonly=True) as (a, _):
            exact(a, expected)
            exact(a, 0x42, 2 * BLOCK)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('prefix-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0x42, 2 * BLOCK)
        exact(b, 0x32)
        assert right.diskseq == seq_b
    if PREFIX_STALE:
        print('PASS: a newer root retired the deferred prefix and never uploaded it', flush=True)
    else:
        print('PASS: the same staged prefix completed on the original ublk; cold bytes exact', flush=True)


def readonly_unlink(left, right):
    def remount(access):
        sp.run(['mount', '-o', f'remount,{access}', ROOT / 'tier'], check=True, timeout=15)

    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    with right.attached('readonly-unlink-sibling') as (b, _):
        seq_b = right.diskseq
        with versity_gateway(READONLY_UNLINK_S3) as (mirror, remote), left.attached(
            'readonly-unlink', follow=True, mirror=mirror, crash=True,
        ) as (a, log), watch_syscall_error(pack_thread(left.pid), 'unlinkat', errno.EROFS) as refused:
            old = installed(left, a, 0x21)
            original = old.read_bytes()
            if remote is not None:
                mirrored_bytes(remote / old.name, original)
            seq_a = left.diskseq
            assert quota(left.project) == 4 * BLOCK
            with old.open('rb') as pin:
                before = os.fstat(pin.fileno())
                assert before.st_nlink == 1 and before.st_blocks * 512 == 3 * BLOCK
                remount('ro')
                try:
                    assert_pack_reads(old, a, 0x21)
                    # Selecting the empty live view needs no new pack and
                    # leaves the initial pack queued for normal retirement.
                    fcntl.ioctl(a, BLKDISCARD, struct.pack('=QQ', 0, BLOCK))
                    os.fsync(a)
                    exact(a, 0)
                    until(lambda: refused() >= 1, log.read_text)
                    print('kernel refused unlink of the queued pack on read-only ext4', flush=True)
                    write(a, 0x56)
                    until(lambda: refused() >= 3,
                          lambda: f'no read-only unlink retry ({refused()} refusals); {log.read_text()}')
                    assert refused() <= 4, 'retirement did not back off'
                    assert left.packs() == {old}
                    assert old.stat().st_ino == before.st_ino and os.fstat(pin.fileno()).st_nlink == 1
                    exact(a, 0x56)
                    exact(b, 0x32)
                    if remote is not None:
                        assert list(remote.glob('*.tpack')) == [remote / old.name]
                    print('read-only unlink retried without withdrawing inode custody', flush=True)
                finally:
                    remount('rw')
                until(lambda: not old.exists(), log.read_text)
                assert os.fstat(pin.fileno()).st_nlink == 0
                assert quota(left.project) == 4 * BLOCK and not left.packs()
                exact(a, 0x56)
            successor = installed(left, a, 0x56, old)
            assert left.packs() == {successor} and quota(left.project) == 4 * BLOCK
            if remote is not None:
                assert (remote / old.name).read_bytes() == original
                mirrored_bytes(remote / successor.name, successor.read_bytes())
                assert {p.name for p in remote.glob('*.tpack')} == {old.name, successor.name}
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
        assert left.packs() == {successor}, 'the owner must be killed, not drained'
        with left.attached('readonly-unlink-cold', readonly=True) as (a, _):
            exact(a, 0x56)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('readonly-unlink-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
        exact(b, 0x32)
        assert right.diskseq == seq_b
    print('PASS: read-only unlink recovered; closing the old pin funded a new pack on the same ublk', flush=True)


def readonly_tier(left, right):
    def remount(access):
        sp.run(['mount', '-o', f'remount,{access}', ROOT / 'tier'], check=True, timeout=15)

    def refusal_lines(trace, directory):
        return [line for thread in trace.parent.glob(f'{trace.name}.*')
                for line in thread.read_text().splitlines()
                if str(directory) in line and 'O_TMPFILE' in line and 'EROFS' in line]

    snapshot = left.target + '@' + '1a' * 16
    if READONLY_S3:
        sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    with versity_gateway(READONLY_S3) as (mirror, remote):
        remount('ro')
        try:
            trace = ROOT / 'oneshot-create.trace'
            with right.attached('oneshot', pack_dir=right.directory, mirror=mirror, create_trace=trace) as (b, log):
                until(lambda: refusal_lines(trace, right.directory), log.read_text)
                exact(b, 0x32)
                # Longer than the first follow retry delay.
                time.sleep(2)
            refused = refusal_lines(trace, right.directory)
            assert len(refused) == 1, refused
            assert 'read-only create refusals:' not in log.read_text()
            assert 'Read-only file system' in log.read_text()
            assert not right.packs()

            with right.attached('readonly-sibling') as (b, _), left.attached(
                'readonly-tier', follow=True, mirror=mirror, crash=READONLY_S3,
            ) as (a, alog), watch_syscall_error(pack_thread(left.pid), 'openat', errno.EROFS) as refused:
                seq = left.diskseq, right.diskseq
                until(lambda: refused() >= 1, alog.read_text)
                # ext4 suspends project quota queries during a read-only remount.
                assert not left.packs()
                exact(a, 0x21)
                write(a, 0x56)
                exact(a, 0x56)
                until(lambda: refused() >= 2,
                      lambda: f'follow stopped retrying the read-only local create: {refused()} traced refusals')
                assert not left.packs()
                if remote is not None:
                    assert not list(remote.glob('*.tpack'))
                remount('rw')
                successor = installed(left, a, 0x56)
                assert left.packs() == {successor} and quota(left.project) == 4 * BLOCK
                if remote is not None:
                    mirrored_bytes(remote / successor.name, successor.read_bytes())
                    assert list(remote.glob('*.tpack')) == [remote / successor.name]
                exact(b, 0x32)
                assert (left.diskseq, right.diskseq) == seq
            if READONLY_S3:
                assert left.packs() == {successor}, 'the owner must be killed, not drained'
            else:
                report = alog.read_text()
                assert re.search(r'auxiliary pack read-only create refusals: (?:[2-9]|[1-9]\d+)\b', report), report
                assert ' retired=1 ' in report and ' quota_bypasses=0 error=None' in report, report
                assert not left.packs() and quota(left.project) == BLOCK
        finally:
            remount('rw')
    assert quota(right.project) == BLOCK
    for v, value in ((left, 0x56), (right, 0x32)):
        with v.attached('readonly-tier-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    if READONLY_S3:
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('readonly-tier-snapshot', readonly=True) as (disk, _):
            exact(disk, 0x21)
        print('PASS: mirrored follow recovered from EROFS on the same ublk; exact cold live and snapshot', flush=True)
    else:
        print('PASS: local follow recovered from EROFS on the same ublk; strict copy did not retry', flush=True)


def anonymous_io_failure(left, right):
    phase = 'write' if sys.argv[4] == 'anonymous-write-eio' else 'sync'
    control = sys.argv[4].endswith('-control')
    gate, faults = ROOT / 'stage-fault', ROOT / 'stage-fault.failed'
    tail = 2 * BLOCK

    def observed_faults():
        return faults.read_text().splitlines() if faults.exists() else []

    with left.attached('stage-io', follow=True, stage_gate=gate, stage_fail=phase) as (a, alog), \
            right.attached('stage-io', follow=True) as (b, blog):
        head = installed(left, a, 0x21)
        sibling = installed(right, b, 0x32)
        old = head.stat().st_ino, sibling.stat().st_ino
        seq = left.diskseq, right.diskseq
        worker = Path(f'/proc/{left.pid}/task', pack_thread(left.pid))
        gate.touch()
        write(a, 0x42, tail)
        try:
            count = 1 if control else 2
            until(lambda: len(observed_faults()) >= count, alog.read_text)
            row = f'{phase} {0 if phase == "write" else 3 * BLOCK}'
            assert observed_faults() == [row] * count, observed_faults()
            assert left.packs() == {head} and quota(21) == 4 * BLOCK
            assert_pack_reads(head, a, 0x21)
            exact(a, 0x42, tail)
            exact(a, 0, BLOCK)
            assert_pack_reads(sibling, b, 0x32)
        finally:
            gate.unlink()
        if control:
            until(lambda: not worker.exists(), alog.read_text)
            assert left.packs() == {head} and observed_faults() == [row]
        else:
            new, = until(lambda: left.packs() - {head}, alog.read_text)
            assert_pack_reads(new, a, 0x42, tail)
            assert quota(21) == 7 * BLOCK
        assert_pack_reads(head, a, 0x21)
        assert_pack_reads(sibling, b, 0x32)
        assert (head.stat().st_ino, sibling.stat().st_ino) == old
        assert (left.diskseq, right.diskseq) == seq
    assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    stats = alog.read_text()
    if control:
        assert 'error=Some' in stats and 'Input/output error' in stats, stats
    else:
        assert f'auxiliary pack unnamed write or sync failures: {count}' in stats and ' error=None' in stats, stats
    for volume, initial in ((left, 0x21), (right, 0x32)):
        with volume.attached('stage-io-cold', readonly=True) as (disk, _):
            exact(disk, initial)
            exact(disk, 0, BLOCK)
            exact(disk, 0x42 if volume is left else 0, tail)
    print(stats, blog.read_text(), sep='', end='', flush=True)
    print(f'PASS: {phase} EIO x{count}; {"control worker stopped" if control else "same attachment recovered"}; '
          'kept original packs, quota and exact cold bytes', flush=True)


def anonymous_stage(left, right):
    project = left.project
    assert right.project == project and quota(project) == 2 * BLOCK
    stage, refusal = ROOT / 'stage-synced', ROOT / 'stage-refusal'
    refusal.mkdir()
    with contextlib.ExitStack() as contender:
        try:
            with left.attached('anonymous', follow=True, crash=True, stage_gate=stage) as (a, alog):
                until(lambda: stage.exists() and stage.stat().st_size != 0, alog.read_text)
                assert tuple(map(int, stage.read_text().split())) == (3 * BLOCK, 3 * BLOCK)
                assert not left.packs() and not right.packs() and quota(project) == 5 * BLOCK
                exact(a, 0x21)
                b, blog = contender.enter_context(right.attached('anonymous', follow=True, gate=refusal))
                seq = right.diskseq
                until((refusal / 'refused').exists, blog.read_text)
                assert not left.packs() and not right.packs() and quota(project) == 5 * BLOCK
                exact(b, 0x32)
            # The contender's failed allocation is still held in the shim.
            # Process death, not its retry, must have freed the anonymous pack.
            assert not left.packs() and not right.packs() and quota(project) == 2 * BLOCK
            exact(b, 0x32)
        finally:
            (refusal / 'release').touch()
        installed(right, b, 0x32)
        assert right.diskseq == seq and quota(project) == 5 * BLOCK and not left.packs()
        exact(b, 0x32)
    report = blog.read_text()
    assert re.search(r'auxiliary pack reads=[1-9]\d* fallbacks=0 retired=1 ', report), report
    assert ' quota_bypasses=1 error=None' in report, report
    assert not left.packs() and not right.packs() and quota(project) == 2 * BLOCK
    for v, value in ((left, 0x21), (right, 0x32)):
        with v.attached('anonymous-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print('PASS: unnamed 12 KiB stage filled the 20 KiB project; owner death freed it, '
          'surviving ublk installed without reattach, and both members reopened exact', flush=True)


def busy_directory(left, right):
    def devices():
        return (set(Path('/sys/class/block').glob('ublkb*')),
                set(Path('/sys/class/ublk-char').iterdir()))

    def group_charge():
        raw = sp.check_output([ROOT / 'quota', '--group', DEVICE, '24601'], text=True, timeout=10)
        return tuple(map(int, raw.split()))

    def refuses(message, *args):
        before = devices()
        member_before = hashlib.sha256(right.image.read_bytes()).digest()
        result = sp.run([CLI, 'block', 'attach', right.target, *right.common, *args],
                        stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=20)
        assert result.returncode != 0 and message in result.stdout, result.stdout
        assert 'carrier: serving' not in result.stdout and 'pack copying disabled' not in result.stdout
        assert devices() == before and not right.packs()
        assert hashlib.sha256(right.image.read_bytes()).digest() == member_before

    quota_policy = dict(quota_identity='21:24601', quota_max_kib='16:32')
    control = os.environ.get('TIDEFS_TEST_BUSY_CEILING_CONTROL') == '1'
    with contextlib.ExitStack() as contender:
        with left.attached('busy-owner', follow=True) as (a, alog):
            pack = installed(left, a, 0x21)
            original = (pack.stat().st_ino, pack.read_bytes())
            seq_a = left.diskseq
            opts = ('--pack-copy-dir', left.directory, '--pack-bytes', '12288')
            project_before = project_charge(21)
            group_before = group_charge()
            assert project_before == (16, 4 * BLOCK), project_before
            assert group_before == (32, project_before[1] + quota(22)), group_before
            if control:
                with right.attached('busy-hard-ceiling-control', follow=True, pack_dir=left.directory,
                                    **quota_policy) as (b, log):
                    assert 'pack copying disabled for this attachment' in log.read_text()
                    exact(b, 0x32)
                print('CONTROL: busy directory bypassed the requested hard block ceiling checks', flush=True)
            else:
                refuses('MemberBusy', *opts, '--pack-follow', '--pack-quota-identity', quota_policy['quota_identity'],
                        '--pack-quota-max-kib', quota_policy['quota_max_kib'])
                print('PASS: hard block ceiling refused a busy destination before exposing a device', flush=True)
            assert project_charge(21) == project_before and group_charge() == group_before
            refuses('MemberBusy', *opts)
            refuses('No such file or directory', '--pack-follow', '--pack-bytes', '12288',
                    '--pack-copy-dir', ROOT / 'missing')
            with tempfile.TemporaryDirectory(prefix='tidefs-mirror-') as credentials:
                netrc = Path(credentials) / 'netrc'
                netrc.write_text('machine 127.0.0.1 login fixture password fixture\n')
                netrc.chmod(0o600)
                refuses('MemberBusy', *opts, '--pack-follow', '--s3-region', 'us-east-1',
                        '--s3-mirror', 'http://127.0.0.1:1/bucket', '--s3-netrc', netrc)
            b, blog = contender.enter_context(right.attached('busy-bypass', follow=True,
                                                             pack_dir=left.directory))
            seq_b = right.diskseq
            assert 'pack copying disabled for this attachment' in blog.read_text()
            exact(b, 0x32)
            write(b, 0x56)
            exact(b, 0x56)
            assert left.packs() == {pack} and (pack.stat().st_ino, pack.read_bytes()) == original
            assert quota(left.project) == 4 * BLOCK
            assert_pack_reads(pack, a, 0x21)
            assert left.diskseq == seq_a
        assert ' retired=1 ' in alog.read_text()
        assert not left.packs() and quota(left.project) == BLOCK
        assert right.diskseq == seq_b
        exact(b, 0x56)
    assert 'auxiliary pack reads=' not in blog.read_text(), blog.read_text()

    with right.attached('busy-restored', follow=True, pack_dir=left.directory, **quota_policy) as (b, log):
        pack = until(lambda: next(iter(left.packs()), None), log.read_text)
        assert_pack_reads(pack, b, 0x56)
    assert not left.packs() and quota(left.project) == BLOCK
    for v, value in ((left, 0x21), (right, 0x56)):
        with v.attached('busy-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print('PASS: busy optional directory bypassed locally; strict modes refused; exact writes and reopens', flush=True)


def pack_at(volume, first_payload):
    # The value at the start of the first frame identifies the unchanged
    # pack in this fixture. The real carrier must still open and verify it.
    def locate():
        for path in volume.packs():
            try:
                with path.open('rb') as f:
                    f.seek(BLOCK + 64)
                    if f.read(1) == bytes([first_payload]):
                        return path
            except FileNotFoundError:
                continue
        return None
    return until(locate, lambda: f'no pack beginning with {first_payload:#x}')


def detach_refusal(left, right):
    tail = 2 * BLOCK
    with right.attached('detach-neighbor', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq = right.diskseq
        with left.attached('detach-uncertain', follow=True) as (a, log):
            head = pack_at(left, 0x21)
            later = until(lambda: next(iter(left.packs() - {head}), None), log.read_text)
            assert_pack_reads(head, a, 0x21)
            assert_pack_reads(later, a, 0x42, tail)
            assert left.packs() == {head, later} and quota(left.project) == 7 * BLOCK
            later_id = later.stat().st_ino
            if DETACH_MISSING:
                # Fault injection on disposable local media. The live map
                # holds the original inode; the member is untouched.
                head.unlink()
            else:
                with head.open('r+b', buffering=0) as backing:
                    byte = os.pread(backing.fileno(), 1, 0)
                    assert len(byte) == 1
                    assert os.pwrite(backing.fileno(), bytes([byte[0] ^ 1]), 0) == 1
            exact(a, 0x21)
            exact(a, 0x42, tail)
        report = log.read_text()
        print(report, end='', flush=True)
        assert 'shutdown phase: backend flush complete' in report
        assert later.exists() and later.stat().st_ino == later_id, 'detach retired the next pack after unconfirmed custody'
        assert 'auxiliary pack detach retirement stopped:' in report and ' retired=0 ' in report, report
        assert ('auxiliary pack retirements refused: 1' in report) == (not DETACH_MISSING), report
        assert left.packs() == ({later} if DETACH_MISSING else {head, later})
        assert quota(left.project) == (4 if DETACH_MISSING else 7) * BLOCK
        assert_pack_reads(sibling, b, 0x32)
        assert right.diskseq == seq
        with left.attached('detach-reopen', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, BLOCK)
            exact(a, 0x42, tail)
    with right.attached('detach-neighbor-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print('PASS: clean detach stopped before the next pack; both members reopened exact', flush=True)


def live_refusal_detach(left, right):
    tail = 2 * BLOCK
    gate = ROOT / 'live-refusal-header'
    gate.mkdir()
    attempts = gate / 'attempts'
    with right.attached('live-refusal-neighbor', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq = right.diskseq
        with left.attached('live-refusal-detach', follow=True, retire_header_gate=gate) as (a, log):
            head = pack_at(left, 0x21)
            later = until(lambda: next(iter(left.packs() - {head}), None), log.read_text)
            assert_pack_reads(head, a, 0x21)
            assert_pack_reads(later, a, 0x42, tail)
            assert left.packs() == {head, later} and quota(left.project) == 7 * BLOCK
            identities = {p: p.stat().st_ino for p in (head, later)}
            worker = Path(f'/proc/{left.pid}/task/{pack_thread(left.pid)}')
            (gate / 'old').symlink_to(head)
            write(a, 0x45)
            try:
                until(attempts.exists, log.read_text)
                with head.open('r+b', buffering=0) as backing:
                    byte = os.pread(backing.fileno(), 1, 0)
                    assert len(byte) == 1
                    assert os.pwrite(backing.fileno(), bytes([byte[0] ^ 1]), 0) == 1
                    os.fsync(backing.fileno())
            finally:
                (gate / 'release').touch()
            until(lambda: not worker.exists(), log.read_text)
            assert b'READ\n' in attempts.read_bytes()
            assert left.packs() == {head, later} and quota(left.project) == 7 * BLOCK
            exact(a, 0x45)
            assert_pack_reads(later, a, 0x42, tail)
        report = log.read_text()
        print(report, end='', flush=True)
        assert 'shutdown phase: backend flush complete' in report
        assert 'auxiliary pack retirements refused: 1' in report, report
        assert later.exists(), 'detach unlinked a later pack after the live retirement refusal'
        assert 'auxiliary pack detach retirement stopped:' in report and ' retired=0 ' in report, report
        assert left.packs() == {head, later} and quota(left.project) == 7 * BLOCK
        assert all(p.stat().st_ino == ino for p, ino in identities.items())
        assert_pack_reads(sibling, b, 0x32)
        assert right.diskseq == seq
        with left.attached('live-refusal-reopen', readonly=True) as (a, _):
            exact(a, 0x45)
            exact(a, 0, BLOCK)
            exact(a, 0x42, tail)
    with right.attached('live-refusal-neighbor-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print('PASS: clean detach retained the live retirement stop; both members reopened exact', flush=True)


def unlink_refusal_detach(left, right):
    tail = 2 * BLOCK
    head = None
    try:
        with right.attached('unlink-neighbor', follow=True) as (b, _):
            sibling = installed(right, b, 0x32)
            seq = right.diskseq
            with left.attached('unlink-refusal', follow=True) as (a, log):
                head = pack_at(left, 0x21)
                later = until(lambda: next(iter(left.packs() - {head}), None), log.read_text)
                assert_pack_reads(head, a, 0x21)
                assert_pack_reads(later, a, 0x42, tail)
                assert left.packs() == {head, later} and quota(left.project) == 7 * BLOCK
                identities = {p: p.stat().st_ino for p in (head, later)}
                worker = Path(f'/proc/{left.pid}/task/{pack_thread(left.pid)}')
                # This is a real ext4 unlink refusal; the pack body is intact.
                sp.run(['chattr', '+i', head], check=True, timeout=10)
                # Withdraw both packs with one committed write, so the first
                # unlink fails while the second pack is already queued.
                with mmap.mmap(-1, 3 * BLOCK) as zeros:
                    assert os.pwritev(a, [zeros], 0) == len(zeros)
                os.fsync(a)
                until(lambda: not worker.exists(), log.read_text)
                assert left.packs() == {head, later} and quota(left.project) == 7 * BLOCK
                exact(a, 0)
                exact(a, 0, tail)
            report = log.read_text()
            print(report, end='', flush=True)
            assert 'shutdown phase: backend flush complete' in report
            assert 'Operation not permitted' in report and 'auxiliary pack detach retirement stopped:' in report, report
            charged = quota(left.project)
            assert later.exists() and charged == 7 * BLOCK, ('detach passed the refused head', charged, report)
            assert ' retired=0 ' in report and left.packs() == {head, later}, report
            assert all(p.stat().st_ino == ino for p, ino in identities.items())
            assert_pack_reads(sibling, b, 0x32)
            assert right.diskseq == seq
            with left.attached('unlink-reopen', readonly=True) as (a, _):
                exact(a, 0)
                exact(a, 0, BLOCK)
                exact(a, 0, tail)
        with right.attached('unlink-neighbor-reopen', readonly=True) as (b, _):
            exact(b, 0x32)
    finally:
        if head is not None and head.exists():
            sp.run(['chattr', '-i', head], check=True, timeout=10)
    print('PASS: ext4 unlink refused; both inodes stayed named and charged; both members reopened exact', flush=True)


def follow_reuse(left, right):
    tail = 2 * BLOCK
    failure = None
    with left.attached('reuse', follow=True) as (a, alog), \
            right.attached('reuse', follow=True) as (b, blog):
        before = pack_at(left, 0x21)
        assert_pack_reads(before, a, 0x21)
        sibling = installed(right, b, 0x32)
        seq = left.diskseq, right.diskseq
        inode = before.stat().st_ino
        old = left.packs()
        assert len(old) == 2 and quota(21) == 7 * BLOCK
        if DAMAGE:
            with before.open('r+b', buffering=0) as f:
                at = 2 * BLOCK + 64
                byte = os.pread(f.fileno(), 1, at)
                assert os.pwrite(f.fileno(), bytes([byte[0] ^ 1]), at) == 1
            exact(a, 0x21)
        write(a, 0x78, tail)
        exact(a, 0x78, tail)
        exact(b, 0x32)

        def replaced():
            packs = left.packs()
            retained = not (packs & old) if DAMAGE else before in packs and packs != old
            return packs if len(packs) == 2 and retained and quota(21) == 7 * BLOCK else None

        try:
            new = until(replaced, lambda: f'pack refresh did not select the expected files: {left.packs()}')
            first = pack_at(left, 0x21)
            if DAMAGE:
                assert first != before and first in new and not before.exists()
            else:
                assert first == before and before.stat().st_ino == inode
            assert_pack_reads(first, a, 0x21)
            assert_pack_reads(next(iter(new - {first})), a, 0x78, tail)
        except AssertionError as error:
            # Keep the negative control's clean detach and quota report.
            failure = error
        assert_pack_reads(sibling, b, 0x32)
        assert (left.diskseq, right.diskseq) == seq
    report = alog.read_text()
    print(report, end='', flush=True)
    assert ' quota_bypasses=0 error=None' in blog.read_text(), blog.read_text()
    assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    with left.attached('reuse-reopen', readonly=True) as (a, _):
        exact(a, 0x21)
        exact(a, 0x78, tail)
    with right.attached('reuse-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    if failure:
        raise failure
    retired = 4 if DAMAGE else 3
    assert f' retired={retired} ' in report and ' quota_bypasses=0 error=None' in report, report
    if DAMAGE:
        assert re.search(r' fallbacks=[1-9]\d* ', report), report
    outcome = 'damaged pack rebuilt' if DAMAGE else 'unchanged inode kept and only one pack replaced'
    print(f'PASS: {outcome} at the fixed quota; sibling and reopens exact', flush=True)


def follow_removed_pack(left, right):
    new_at, keep_at = 2 * BLOCK, 4 * BLOCK
    gate = ROOT / 'edquot'
    gate.mkdir()
    with left.attached('removed', follow=True, gate=gate) as (a, alog), \
            right.attached('removed', follow=True) as (b, blog):
        old = pack_at(left, 0x21)
        kept = until(lambda: next(iter(left.packs() - {old}), None), alog.read_text)
        assert_pack_reads(old, a, 0x21)
        assert_pack_reads(kept, a, 0x42, keep_at)
        sibling = installed(right, b, 0x32)
        identity = kept.stat().st_ino
        seq = left.diskseq, right.diskseq
        assert left.packs() == {old, kept} and quota(21) == 7 * BLOCK
        with old.open('rb') as pin:
            try:
                # One committed write removes both old placements and adds
                # two disjoint placements. It does not update the kept pack.
                with mmap.mmap(-1, 3 * BLOCK) as data:
                    data[new_at:] = bytes([0x78]) * BLOCK
                    assert os.pwritev(a, [data], 0) == len(data)
                os.fsync(a)
                until((gate / 'refused').exists, alog.read_text)
            finally:
                (gate / 'release').touch()
            until(lambda: not old.exists(), alog.read_text)
            until((gate / 'retry-refused').exists, alog.read_text)
            assert os.fstat(pin.fileno()).st_nlink == 0
            assert left.packs() == {kept}, 'withdrew the unchanged pack after quota refusal'
            assert quota(21) == 7 * BLOCK, 'unlinked open inode lost its project charge'
            exact(a, 0)
            exact(a, 0x78, new_at)
            assert_pack_reads(kept, a, 0x42, keep_at)
            assert_pack_reads(sibling, b, 0x32)

        def replaced():
            packs = left.packs()
            assert kept in packs and kept.stat().st_ino == identity
            return packs - {kept} if len(packs) == 2 and quota(21) == 7 * BLOCK else None

        (new,) = until(replaced, alog.read_text)
        assert_pack_reads(new, a, 0x78, new_at)
        assert_pack_reads(kept, a, 0x42, keep_at)
        assert_pack_reads(sibling, b, 0x32)
        assert (left.diskseq, right.diskseq) == seq
    report = alog.read_text()
    print(report, end='', flush=True)
    assert re.search(r' quota_bypasses=(?:[2-9]|[1-9]\d+) error=None', report), report
    assert ' quota_bypasses=0 error=None' in blog.read_text()
    assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    with left.attached('removed-reopen', readonly=True) as (a, _):
        exact(a, 0)
        exact(a, 0x78, new_at)
        exact(a, 0x42, keep_at)
    with right.attached('removed-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    print('PASS: wholly removed pack retired; open inode stayed charged, unchanged pack and reopens exact', flush=True)


def follow_reuse_short(left, right):
    tail = 2 * BLOCK
    head_value = 0x21
    failure = None
    snapshot = left.target + '@' + '1a' * 16
    if SELECTIVE_S3:
        sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    with versity_gateway(SELECTIVE_S3) as (mirror, remote), \
            left.attached('reuse-short', follow=True, pack_bytes=4 * BLOCK,
                          mirror=mirror, crash=SELECTIVE_S3) as (a, alog), \
            right.attached('reuse-short', follow=True) as (b, blog):
        before = installed(left, a, 0x21)
        sibling = installed(right, b, 0x32)
        inode = before.stat().st_ino
        seq = left.diskseq, right.diskseq
        assert before.stat().st_size == 3 * BLOCK and quota(21) == 4 * BLOCK
        if remote is not None:
            mirrored_bytes(remote / before.name, before.read_bytes())
        write(a, 0x78, tail)
        exact(a, 0x21)
        exact(a, 0x78, tail)
        try:
            def refreshed():
                packs = left.packs()
                assert before in packs, 'refresh withdrew the unchanged short pack'
                return packs - {before} if len(packs) == 2 and quota(21) == 7 * BLOCK else None

            (new,) = until(refreshed, lambda: f'no reused short pack and exact successor: {left.packs()}')
            assert before.stat().st_ino == inode and new.stat().st_size == 3 * BLOCK
            assert_pack_reads(before, a, 0x21)
            assert_pack_reads(new, a, 0x78, tail)
            if remote is not None:
                kept = new.read_bytes()
                mirrored_bytes(remote / new.name, kept)
                assert {p.name for p in remote.glob('*.tpack')} == {before.name, new.name}
            if REUSE_BOUNDARY:
                tail_inode = new.stat().st_ino
                head_value = 0x63
                with before.open('rb') if remote is not None else contextlib.nullcontext() as pin:
                    write(a, head_value)
                    exact(a, head_value)
                    exact(a, 0x78, tail)
                    if pin is not None:
                        until(lambda: not before.exists(), alog.read_text)
                        assert os.fstat(pin.fileno()).st_nlink == 0
                        assert left.packs() == {new} and quota(21) == 7 * BLOCK
                        assert {p.name for p in remote.glob('*.tpack')} == {before.name, new.name}
                        exact(a, head_value)
                        assert_pack_reads(new, a, 0x78, tail)

                def boundary_replaced():
                    packs = left.packs()
                    assert new in packs, 'refresh withdrew the unchanged later pack'
                    return packs - {new} if before not in packs and len(packs) == 2 and quota(21) == 7 * BLOCK else None

                (replaced,) = until(boundary_replaced, lambda: f'no narrow replacement: {left.packs()}')
                assert new.stat().st_ino == tail_inode and replaced.stat().st_size == 3 * BLOCK
                assert_pack_reads(replaced, a, head_value)
                assert_pack_reads(new, a, 0x78, tail)
                if remote is not None:
                    mirrored_bytes(remote / replaced.name, replaced.read_bytes())
                    assert {p.name for p in remote.glob('*.tpack')} == {before.name, new.name, replaced.name}
                    assert (remote / new.name).read_bytes() == kept
        except AssertionError as error:
            if SELECTIVE_S3:
                raise
            failure = error
        assert_pack_reads(sibling, b, 0x32)
        assert (left.diskseq, right.diskseq) == seq

    report = alog.read_text()
    print(report, end='', flush=True)
    if SELECTIVE_S3:
        assert left.packs() == {new, replaced} and quota(21) == 7 * BLOCK
        assert not right.packs() and quota(22) == BLOCK
    else:
        assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    with left.attached('reuse-short-reopen', readonly=True) as (a, _):
        exact(a, head_value)
        exact(a, 0, BLOCK)
        exact(a, 0x78, tail)
    with right.attached('reuse-short-reopen', readonly=True) as (b, _):
        exact(b, 0x32)
    if failure:
        raise failure
    if SELECTIVE_S3:
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('reuse-short-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, BLOCK)
            exact(a, 0, tail)
        print('PASS: unchanged inode and exact S3 mirrors across local quota reuse; cold live and snapshot exact',
              flush=True)
        return
    retired = 3 if REUSE_BOUNDARY else 2
    expect_bypasses = 1 if SELECTIVE else 0
    assert f' retired={retired} ' in report and f' quota_bypasses={expect_bypasses} error=None' in report, report
    assert ' quota_bypasses=0 error=None' in blog.read_text(), blog.read_text()
    if SELECTIVE:
        print('PASS: only changed pack withdrawn and replaced after EDQUOT at 28 KiB; sibling and reopens exact', flush=True)
    elif REUSE_BOUNDARY:
        print('PASS: later pack kept across earlier overwrite under 40 KiB quota; sibling and reopens exact', flush=True)
    else:
        print('PASS: complete short pack kept across append under 28 KiB quota; sibling and reopens exact', flush=True)


def fill_tier(path):
    # Allocate real blocks in the tier's parent project, not either cache's
    # quota. Try progressively shorter allocations as free space runs out.
    with path.open('xb') as f:
        stat = os.fstatvfs(f.fileno())
        assert stat.f_frsize == BLOCK
        length = 0
        blocks = stat.f_bfree
        while blocks:
            try:
                os.posix_fallocate(f.fileno(), length, blocks * BLOCK)
            except OSError as error:
                assert error.errno == errno.ENOSPC, error
                blocks //= 2
            else:
                length += blocks * BLOCK
        os.fsync(f.fileno())
        stat = os.fstatvfs(f.fileno())
        assert stat.f_bavail == 0, stat


def full_tier(left, right):
    filler = ROOT / 'tier' / 'fill'
    failure = None
    with left.attached('full', follow=True) as (a, alog), \
            right.attached('full', follow=True) as (b, blog):
        old_a = installed(left, a, 0x21)
        old_b = installed(right, b, 0x32)
        seq = left.diskseq, right.diskseq
        with old_a.open('rb') as pinned:
            fill_tier(filler)
            try:
                assert quota(21) == quota(22) == 4 * BLOCK
                write(a, 0x45)
                exact(a, 0x45)
                assert_pack_reads(old_b, b, 0x32)
                try:
                    until(lambda: not old_a.exists(),
                          lambda: 'full tier did not withdraw the stale installed pack')
                    assert not left.packs() and os.fstat(pinned.fileno()).st_nlink == 0
                    assert quota(21) == 4 * BLOCK
                except AssertionError as error:
                    failure = error
            finally:
                filler.unlink()
        if failure is None:
            new_a = installed(left, a, 0x45, old_a)
            assert left.packs() == {new_a} and quota(21) == 4 * BLOCK
        exact(a, 0x45)
        assert_pack_reads(old_b, b, 0x32)
        assert (left.diskseq, right.diskseq) == seq
    report, sibling = alog.read_text(), blog.read_text()
    print(report, sibling, sep='', end='', flush=True)
    assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    for v, value in ((left, 0x45), (right, 0x32)):
        with v.attached('full-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    if failure:
        raise failure
    assert ' retired=2 ' in report and re.search(r' space_bypasses=[1-9]\d* quota_bypasses=0 error=None', report), report
    assert ' space_bypasses=0 quota_bypasses=0 error=None' in sibling, sibling
    print('PASS: full tier retried the same committed root; sibling and reopens exact', flush=True)


def link_space(left, right):
    trace = ROOT / 'left-links.log'
    failure = None
    with left.attached('link-space', follow=True, link_trace=trace) as (a, alog), \
            right.attached('link-space', follow=True) as (b, blog):
        old_a = installed(left, a, 0x21)
        old_b = installed(right, b, 0x32)
        seq = left.diskseq, right.diskseq
        with old_a.open('rb') as pinned:
            write(a, 0x45)
            until(lambda: 'ENOSPC' in trace.read_text(), trace.read_text)
            exact(a, 0x45)
            try:
                until(lambda: not old_a.exists(), alog.read_text)
                assert not left.packs() and os.fstat(pinned.fileno()).st_nlink == 0
                assert quota(21) == 4 * BLOCK
            except AssertionError as error:
                failure = error
        if failure is None:
            new_a = installed(left, a, 0x45, old_a)
            assert left.packs() == {new_a} and quota(21) == 4 * BLOCK
        exact(a, 0x45)
        assert_pack_reads(old_b, b, 0x32)
        assert (left.diskseq, right.diskseq) == seq
    report, sibling = alog.read_text(), blog.read_text()
    print(report, sibling, sep='', end='', flush=True)
    assert not left.packs() and not right.packs() and (quota(21), quota(22)) == (BLOCK, BLOCK)
    for v, value in ((left, 0x45), (right, 0x32)):
        with v.attached('link-space-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    calls = [line for line in trace.read_text().splitlines() if 'linkat(' in line]
    assert all('.tpack' in line for line in calls), calls
    assert len(calls) >= 2 and ' = 0' in calls[0] and 'ENOSPC' in calls[1] and '(INJECTED)' in calls[1], calls
    if failure:
        assert len(calls) == 2 and ' space_bypasses=0 quota_bypasses=0 error=Some(' in report, (calls, report)
        raise failure
    assert len(calls) == 3 and ' = 0' in calls[2], calls
    assert ' retired=2 ' in report and ' space_bypasses=1 quota_bypasses=0 error=None' in report, report
    assert ' space_bypasses=0 quota_bypasses=0 error=None' in sibling, sibling
    print('PASS: anonymous link refusal retried the same root; sibling and reopens exact', flush=True)


def retry_retirement_sync(left, right):
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    gate = ROOT / 'retire'
    gate.mkdir()
    attempts = gate / 'attempts'
    with right.attached('retire-sync', follow=True) as (b, _):
        old_b = installed(right, b, 0x32)
        seq_b = right.diskseq
        with left.attached('retire-sync', follow=True, crash=True, retire_gate=gate) as (a, alog):
            old = installed(left, a, 0x21)
            seq_a = left.diskseq
            assert quota(21) == 4 * BLOCK
            (gate / 'old').symlink_to(old)
            write(a, 0x45)
            until(attempts.exists, alog.read_text)
            assert not old.exists() and not left.packs()
            assert quota(21) == 4 * BLOCK, 'unconfirmed unlink released its inode prematurely'
            try:
                until(lambda: attempts.read_bytes().count(b'EIO\n') >= 3,
                      lambda: f'no live directory-sync retry: {attempts.read_bytes()!r}')
                assert not left.packs() and quota(21) == 4 * BLOCK
                exact(a, 0x45)
                assert_pack_reads(old_b, b, 0x32)
                assert attempts.read_bytes().count(b'EIO\n') <= 4, 'retry loop did not back off'
            finally:
                (gate / 'release').touch()
            successor = installed(left, a, 0x45, old)
            assert left.packs() == {successor} and quota(21) == 4 * BLOCK
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
            exact(a, 0x45)
            exact(b, 0x32)
            print('PASS: confirmed retirement enabled a replacement allocation on the original device', flush=True)
        assert left.packs() == {successor}, 'the owner must be killed, not drained'
        assert right.diskseq == seq_b
        assert_pack_reads(old_b, b, 0x32)
        with left.attached('retire-cold', readonly=True) as (a, _):
            exact(a, 0x45)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('retire-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
    print('PASS: cold live data and snapshot exact; sibling served continuously', flush=True)


def custody_limit(left, right):
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    gate = ROOT / 'custody-retire'
    gate.mkdir()
    cap = 3 * BLOCK
    tail = 2 * BLOCK
    def discard(disk, offset):
        fcntl.ioctl(disk, BLKDISCARD, struct.pack('=QQ', offset, BLOCK))
        os.fsync(disk)
        exact(disk, 0, offset)

    with right.attached('custody-sibling', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        with left.attached('custody', follow=True, retire_gate=gate,
                           custody_bytes=None if CUSTODY_CONTROL else cap) as (a, log):
            old = installed(left, a, 0x21)
            seq = (left.diskseq, right.diskseq)
            assert quota(21) == 4 * BLOCK
            write(a, 0x67, tail)
            before = {old}
            if CUSTODY_CONTROL:
                extra = until(lambda: next(iter(left.packs() - {old}), None), log.read_text)
                assert_pack_reads(extra, a, 0x67, tail)
                before.add(extra)
                assert left.packs() == before and quota(21) == 7 * BLOCK
                print('PASS: unchanged attachment fits two packs within ext4 quota', flush=True)
            else:
                # Direct reads must keep hitting the old pack while the
                # unadmitted growth still reads from the canonical member.
                for _ in range(10):
                    exact(a, 0x67, tail)
                    assert_pack_reads(old, a, 0x21)
                    assert left.packs() == {old} and quota(21) == 4 * BLOCK
                    time.sleep(.15)
            discard(a, tail)
            (gate / 'old').symlink_to(old)
            write(a, 0x45)
            if not CUSTODY_CONTROL:
                attempts = gate / 'attempts'
                try:
                    until(lambda: attempts.exists() and attempts.read_bytes().count(b'EIO\n') >= 3, log.read_text)
                    assert not old.exists() and not left.packs()
                    assert quota(21) == 4 * BLOCK
                    exact(a, 0x45)
                    assert_pack_reads(sibling, b, 0x32)
                    print('PASS: unconfirmed unlink held the pack and blocked replacement', flush=True)
                finally:
                    (gate / 'release').touch()
            else:
                (gate / 'release').touch()
            def settled_replacement():
                current = left.packs()
                return next(iter(current)) if len(current) == 1 and not current & before \
                    and quota(21) == 4 * BLOCK else None

            replacement = until(settled_replacement, log.read_text)
            assert_pack_reads(replacement, a, 0x45)
            assert (left.diskseq, right.diskseq) == seq
            assert_pack_reads(sibling, b, 0x32)
            exact(a, 0, tail)
        report = log.read_text()
        if not CUSTODY_CONTROL:
            row = re.search(r'auxiliary pack custody peak_bytes=(\d+) bypasses=(\d+)', report)
            assert row and int(row[1]) == cap and int(row[2]) >= 2, report
            assert 'space_bypasses=0 quota_bypasses=0' in report
            print(row[0], flush=True)
        else:
            assert 'auxiliary pack custody peak_bytes=' not in report
        with left.attached('custody-cold', readonly=True) as (a, _):
            exact(a, 0x45)
            exact(a, 0, tail)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('custody-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, tail)
        assert right.diskseq == seq[1]
        assert_pack_reads(sibling, b, 0x32)
    print('PASS: exact live and cold bytes, snapshot, same-device refill and continuous sibling', flush=True)


def node_custody(left, right):
    policy = Path('/run/tidefs/cache-pack-pages')
    stat = policy.stat()
    assert stat.st_size == 3
    identity = f'{os.major(stat.st_dev):02x}:{os.minor(stat.st_dev):02x}:{stat.st_ino}'

    def ranges():
        rows = [line.split() for line in Path('/proc/locks').read_text().splitlines()]
        return [tuple(line[1:4] + line[6:]) for line in rows if len(line) >= 8 and line[5] == identity
                and line[1] == 'OFDLCK']

    held = [('OFDLCK', 'ADVISORY', 'WRITE', '0', '2')]
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    gate = ROOT / 'node-retire'
    gate.mkdir()
    with contextlib.ExitStack() as live:
        a, alog = live.enter_context(left.attached('node-holder', follow=True, crash=NODE_LOSS, retire_gate=gate))
        original = installed(left, a, 0x21)
        seq_a = left.diskseq
        assert ranges() == held and quota(21) == 4 * BLOCK
        with right.attached('node-waiter', follow=True) as (b, blog):
            seq_b = right.diskseq
            for _ in range(10):
                exact(b, 0x32)
                assert ranges() == held and not right.packs() and quota(22) == BLOCK
                time.sleep(.15)
            if NODE_LOSS:
                live.close()
                assert left.packs() == {original} and quota(21) == 4 * BLOCK
                print('PASS: lost owner left its disk charge; waiter can reuse the released lock', flush=True)
            else:
                (gate / 'old').symlink_to(original)
                fcntl.ioctl(a, BLKDISCARD, struct.pack('=QQ', 0, BLOCK))
                os.fsync(a)
                attempts = gate / 'attempts'
                try:
                    until(lambda: attempts.exists() and attempts.read_bytes().count(b'EIO\n') >= 3, alog.read_text)
                    assert not original.exists() and not left.packs()
                    assert ranges() == held and quota(21) == 4 * BLOCK and not right.packs()
                    exact(a, 0)
                    exact(b, 0x32)
                    print('PASS: uncertain retirement kept the shared lock; both foreground reads exact', flush=True)
                finally:
                    (gate / 'release').touch()
            replacement = installed(right, b, 0x32)
            assert ranges() == held and quota(22) == 4 * BLOCK and right.diskseq == seq_b
            if not NODE_LOSS:
                assert quota(21) == BLOCK and left.diskseq == seq_a
                exact(a, 0)
                live.close()
            with left.attached('node-cold', readonly=True) as (cold, _):
                exact(cold, 0x21 if NODE_LOSS else 0)
            sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
            with left.attached('node-snapshot', readonly=True) as (cold, _):
                exact(cold, 0x21)
            assert_pack_reads(replacement, b, 0x32)
            assert right.diskseq == seq_b
        report = blog.read_text()
        count = re.search(r'auxiliary pack node custody bypasses=(\d+)', report)
        assert count and int(count[1]) >= 2 and 'space_bypasses=0 quota_bypasses=0' in report, report
        print(count[0], flush=True)
    assert not ranges()
    if not NODE_LOSS:
        assert not left.packs() and quota(21) == BLOCK
    assert not right.packs() and quota(22) == BLOCK
    print('PASS: exact live and snapshot reads; same waiter acquired and returned node credit', flush=True)


def node_quota_loss(left, right):
    owner_attr = 'user.tidefs.pack-quota-owner'
    required = '--require-pack-node-custody'
    group = '24601'
    # The ext4 directory and its quota-owner xattr each cost one page.
    directory_pages, pack_pages = 2, 3
    full_pages = 2 * directory_pages + pack_pages
    policy = Path('/run/tidefs/cache-pack-pages')
    assert not policy.exists()
    for vol in (left, right):
        os.setxattr(vol.directory, owner_attr, f'v1:{vol.target.replace("/", ":")}:{vol.project}:{group}'.encode())

    def strict(vol):
        return {'quota_identity': f'{vol.project}:{group}', 'quota_max_kib': f'{20 if vol is left else 40}:28',
                'require_quota_owner': True, 'mirror': (required,)}

    def group_charge(expected):
        row = sp.check_output([ROOT / 'quota', '--group', DEVICE, group], text=True, timeout=10)
        assert tuple(map(int, row.split())) == (28, expected * BLOCK), row

    def node_ranges():
        rows = [line.split() for line in Path('/proc/locks').read_text().splitlines()]
        return [tuple(line[1:4] + line[6:]) for line in rows if len(line) >= 8 and line[5] == identity
                and line[1] == 'OFDLCK']

    args = [CLI, 'block', 'attach', right.target, *right.common, '--pack-follow',
            '--pack-copy-dir', right.directory, '--pack-bytes', '12288', '--pack-quota-identity',
            f'{right.project}:{group}', '--pack-quota-max-kib', '40:28', '--require-pack-quota-owner']
    slots = Path('/sys/class/ublk-char')
    before = set(slots.iterdir())
    member = hashlib.sha256(right.image.read_bytes()).digest()
    refused = sp.run([*args, required], stdout=sp.PIPE, stderr=sp.STDOUT, text=True, timeout=15)
    assert refused.returncode != 0 and 'auxiliary pack node custody policy required' in refused.stdout, refused.stdout
    assert set(slots.iterdir()) == before and not right.packs()
    assert hashlib.sha256(right.image.read_bytes()).digest() == member
    group_charge(2 * directory_pages)
    sp.run([CLI, 'pool', 'cache-pack-pages', '3', '--initialize'], check=True, timeout=15)
    st = policy.stat()
    assert st.st_size == 3
    identity = f'{os.major(st.st_dev):02x}:{os.minor(st.st_dev):02x}:{st.st_ino}'
    held = [('OFDLCK', 'ADVISORY', 'WRITE', '0', '2')]
    gate = ROOT / 'orphan-edquot'
    gate.mkdir()
    snap = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snap, *left.common], check=True, timeout=30)
    with contextlib.ExitStack() as owner:
        a, alog = owner.enter_context(left.attached('tier-owner', follow=True, crash=True, **strict(left)))
        old = installed(left, a, 0x21)
        assert node_ranges() == held and left.packs() == {old} and quota(21) == (directory_pages + pack_pages) * BLOCK
        group_charge(full_pages)
        with right.attached('tier-waiter', follow=True, gate=gate, **strict(right)) as (b, blog):
            seq = right.diskseq
            for _ in range(10):
                exact(b, 0x32)
                assert not right.packs() and not (gate / 'refused').exists() and node_ranges() == held
                time.sleep(.15)
            with old.open('rb') as pin:
                owner.close()
                try:
                    # No owner can hold the old lease now. Observe a new trial's
                    # lease pinned at a real EDQUOT from the shared disk tier.
                    until((gate / 'refused').exists, blog.read_text)
                    assert node_ranges() == held and not right.packs() and quota(22) == directory_pages * BLOCK
                    assert left.packs() == {old} and quota(21) == (directory_pages + pack_pages) * BLOCK
                    group_charge(full_pages)
                    exact(b, 0x32)
                    with left.attached('tier-cold', readonly=True) as (cold, _):
                        exact(cold, 0x21)
                    st = os.fstat(pin.fileno())
                    assert (st.st_dev, st.st_ino) == (old.stat().st_dev, old.stat().st_ino)
                    old.unlink()  # Fixture owns exactly this abandoned inode.
                    (gate / 'release').touch()
                    until((gate / 'retry-refused').exists, blog.read_text)
                    assert os.fstat(pin.fileno()).st_nlink == 0 and not right.packs()
                    group_charge(full_pages)
                    assert quota(21) == (directory_pages + pack_pages) * BLOCK and right.diskseq == seq
                    exact(b, 0x32)
                    print('GROUP EDQUOT after owner loss and again after unlink; 28 KiB still charged', flush=True)
                finally:
                    (gate / 'release').touch(exist_ok=True)
            replacement = installed(right, b, 0x32)
            assert replacement.exists() and node_ranges() == held and right.diskseq == seq
            assert quota(21) == directory_pages * BLOCK and quota(22) == (directory_pages + pack_pages) * BLOCK
            group_charge(full_pages)
        report = blog.read_text()
        assert re.search(r'auxiliary pack node custody bypasses=[1-9]\d*', report), report
        assert re.search(r' quota_bypasses=[2-9]\d*| quota_bypasses=1\d+', report), report
    assert not node_ranges() and not left.packs() and not right.packs()
    group_charge(2 * directory_pages)
    sp.run([CLI, 'snapshot', 'rollback', snap, *left.common], check=True, timeout=30)
    for vol, value in ((left, 0x21), (right, 0x32)):
        with vol.attached('tier-final', readonly=True) as (cold, _):
            exact(cold, value)
    print('PASS: node and disk ceilings compose through owner loss, final close, and exact reopen', flush=True)


def node_custody_policy(left, right):
    policy = Path('/run/tidefs/cache-pack-pages')
    assert not policy.exists()

    def change(pages, *flags, refusal=None):
        reply = sp.run([CLI, 'pool', 'cache-pack-pages', str(pages), *flags],
                       capture_output=True, text=True, timeout=15)
        if refusal:
            assert reply.returncode == 1 and refusal in reply.stderr, reply
        else:
            reply.check_returncode()
        return reply.stdout.strip()

    def state():
        st = policy.stat()
        return st.st_dev, st.st_ino, st.st_size, st.st_mode & 0o777, st.st_nlink

    blocked = 'node custody policy is held by an attachment, pack lease, or policy update'
    change(3, refusal='no node custody policy; initialize it first')
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    with left.attached('policy-before-initialize', follow=True) as (a, _):
        pack = installed(left, a, 0x21)
        seq = left.diskseq
        change(3, '--initialize', refusal=blocked)
        assert not policy.exists() and left.diskseq == seq
        assert_pack_reads(pack, a, 0x21)
    assert not left.packs() and quota(21) == BLOCK
    assert change(3, '--initialize') == 'Initialized node pack custody pages: 3'
    original = state()
    assert original[2:] == (3, 0o600, 1)
    change(6, '--initialize', refusal='a node custody policy already exists')
    assert state() == original
    print('PASS: unconfigured follower blocked initialization; drained initialization was exclusive', flush=True)

    with left.attached('policy-holder', follow=True) as (a, _):
        original_pack = installed(left, a, 0x21)
        seq_a = left.diskseq
        with right.attached('policy-waiter', follow=True) as (b, blog):
            seq_b = right.diskseq
            for request in (0, 3, 6):
                change(request, refusal=blocked)
                assert state() == original and not right.packs()
                exact(b, 0x32)
                assert_pack_reads(original_pack, a, 0x21)
                time.sleep(.6)
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
        assert re.search(r'auxiliary pack node custody bypasses=[1-9]\d*', blog.read_text())
    assert not left.packs() and not right.packs()
    assert change(6) == 'Configured node pack custody pages: 3 -> 6'
    assert state() == (*original[:2], 6, *original[3:])
    with left.attached('policy-grown-left', follow=True) as (a, _):
        pack_a = installed(left, a, 0x21)
        with right.attached('policy-grown-right', follow=True) as (b, _):
            pack_b = installed(right, b, 0x32)
            assert_pack_reads(pack_a, a, 0x21)
            assert_pack_reads(pack_b, b, 0x32)
            change(0, refusal=blocked)
    print('PASS: drained in-place growth let both owners serve verified packs', flush=True)

    assert change(0) == 'Configured node pack custody pages: 6 -> 0'
    assert state() == (*original[:2], 0, *original[3:])
    with left.attached('policy-zero', follow=True) as (a, alog):
        write(a, 0x45)
        for _ in range(10):
            exact(a, 0x45)
            assert not left.packs() and quota(21) == BLOCK
            time.sleep(.15)
        change(3, refusal=blocked)
    assert re.search(r'auxiliary pack node custody bypasses=[1-9]\d*', alog.read_text())
    with left.attached('policy-cold', readonly=True) as (cold, _):
        exact(cold, 0x45)
    sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
    with left.attached('policy-snapshot', readonly=True) as (cold, _):
        exact(cold, 0x21)
    assert not left.packs() and not right.packs() and state()[2] == 0
    print('PASS: zero retained nothing and cold live and snapshot data stayed exact', flush=True)


@contextlib.contextmanager
def versity_gateway(enabled, *, deferred=False):
    if not enabled:
        yield (), None
        return
    gateway = ROOT / 'gateway'
    bucket = gateway / 'tidefs-test'
    bucket.mkdir(parents=True)
    # Use a root-owned credential path even when QA scratch is in a user home.
    with tempfile.TemporaryDirectory(prefix='tidefs-gateway-', dir='/tmp') as credentials:
        netrc = Path(credentials) / 'gateway.netrc'
        login, password = secrets.token_hex(24), secrets.token_hex(24)
        with os.fdopen(os.open(netrc, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'w') as f:
            f.write(f'machine 127.0.0.1 login {login} password {password}\n')
        with socket.socket() as listener:
            listener.bind(('127.0.0.1', 0))
            address = listener.getsockname()
        endpoint = f'{address[0]}:{address[1]}'
        child = None

        def start():
            nonlocal child
            assert child is None
            child = sp.Popen([os.environ['TIDEFS_TEST_VERSITYGW'], '--port', endpoint, 'posix', gateway],
                             cwd=ROOT, env={'HOME': str(ROOT), 'ROOT_ACCESS_KEY_ID': login,
                                            'ROOT_SECRET_ACCESS_KEY': password}, stdin=sp.DEVNULL,
                             stdout=sp.DEVNULL, stderr=sp.DEVNULL)

            def ready():
                assert child.poll() is None, 'VersityGW exited'
                try:
                    with socket.create_connection(address, timeout=1):
                        return True
                except ConnectionRefusedError:
                    return False
            until(ready, lambda: 'VersityGW did not start')

        try:
            if not deferred:
                start()
            config = ('--s3-region', 'us-east-1', '--s3-mirror',
                      f'http://{endpoint}/{bucket.name}/node', '--s3-netrc', netrc)
            if deferred:
                yield config, bucket / 'node', start
            else:
                yield config, bucket / 'node'
        finally:
            if child is not None:
                child.kill()
                child.wait(timeout=10)


def mirror_stop(left, right):
    phase = 'PUT' if MIRROR_STOP_PUT else 'GET'
    held = threading.Event()
    release = threading.Event()
    put, get = [], []
    replacement_readback = threading.Event()

    class Gateway(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_PUT(self):
            assert self.headers['Authorization'].startswith('AWS4-HMAC-SHA256 ')
            assert self.headers['If-None-Match'] == '*'
            assert int(self.headers['Content-Length']) == 3 * BLOCK
            body = self.rfile.read(3 * BLOCK)
            assert self.headers['x-amz-content-sha256'] == hashlib.sha256(body).hexdigest()
            put.append((self.path, body))
            if phase == 'PUT' and len(put) == 1:
                held.set()
                release.wait(32)
                return
            self.send_response(200)
            self.send_header('Content-Length', '0')
            self.end_headers()

        def do_GET(self):
            assert self.headers['Authorization'].startswith('AWS4-HMAC-SHA256 ')
            get.append(self.path)
            if self.path == put[0][0]:
                if phase == 'GET':
                    held.set()
                release.wait(32)
                return
            body, = [body for path, body in put if path == self.path]
            self.send_response(200)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            replacement_readback.set()

    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    with right.attached('stop-sibling', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with tempfile.TemporaryDirectory(prefix='tidefs-mirror-stop-') as credentials, \
                ThreadingHTTPServer(('127.0.0.1', 0), Gateway) as server:
            netrc = Path(credentials) / 'netrc'
            netrc.write_text(f'machine 127.0.0.1 login {secrets.token_hex(16)} password {secrets.token_hex(16)}\n')
            t = threading.Thread(target=server.serve_forever)
            t.start()
            try:
                port = server.server_address[1]
                mirror = ['--s3-region', 'us-east-1', '--s3-mirror', f'http://127.0.0.1:{port}/bucket',
                          '--s3-netrc', netrc]
                with left.attached('mirror-stop', follow=True, mirror=mirror, stop_timeout=32) as (a, log):
                    seq_a = left.diskseq
                    assert held.wait(8), log.read_text()
                    (path, body), = put
                    (local,) = left.packs()
                    assert body == local.read_bytes() and path == f'/bucket/{local.name}'
                    curl, = {int(pid) for task in Path(f'/proc/{left.pid}/task').iterdir()
                             for pid in (task / 'children').read_text().split()}
                    assert Path(f'/proc/{curl}/exe').resolve() == Path('/usr/bin/curl').resolve()
                    assert_pack_reads(local, a, 0x21, seconds=3)
                    assert Path(f'/proc/{curl}').exists(), 'curl left before the local read'
                    print(f'original ublk descriptor reads installed local pack during held {phase}', flush=True)
                    if MIRROR_STALE:
                        assert quota(left.project) == 4 * BLOCK
                        started = time.monotonic()
                        write(a, 0x63)
                        exact(a, 0x63)
                        until(lambda: not Path(f'/proc/{curl}').exists(),
                              lambda: f'obsolete {phase} still holds curl and its old pack after sync', 3)
                        assert replacement_readback.wait(4), log.read_text()
                        (new,) = left.packs()
                        assert new != local and not local.exists() and quota(left.project) == 4 * BLOCK
                        assert put[1:] == [(f'/bucket/{new.name}', new.read_bytes())], put
                        assert_pack_reads(new, a, 0x63, seconds=3)
                        print(f'cancelled obsolete {phase}; replaced charged inode and verified new signed pack in {time.monotonic()-started:.3f}s', flush=True)
                    else:
                        write(a, 0x63, 2 * BLOCK)
                        exact(a, 0x21)
                        exact(a, 0x63, 2 * BLOCK)
                    assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
                    began = time.monotonic()
                elapsed = time.monotonic() - began
                print(f'clean stop during held {phase}: {elapsed:.3f}s; PUTs={len(put)} GETs={len(get)}', flush=True)
                assert elapsed < 3, 'local shutdown waited for optional mirror network I/O'
                assert not Path(f'/proc/{curl}').exists(), 'stopped mirror curl was not reaped'
                assert get == (([path] if phase == 'GET' else []) +
                               ([put[1][0]] if MIRROR_STALE else [])), get
                if MIRROR_STALE:
                    assert ' remote_verified_bytes=12 KiB remote_failures=0 ' in log.read_text(), log.read_text()
                else:
                    assert ' remote_verified_bytes=0 B remote_failures=0 ' in log.read_text(), log.read_text()
                assert not left.packs() and quota(left.project) == BLOCK
            finally:
                release.set()
                server.shutdown()
                t.join()
        with left.attached('mirror-stop-cold', readonly=True) as (a, _):
            exact(a, 0x63 if MIRROR_STALE else 0x21)
            exact(a, 0 if MIRROR_STALE else 0x63, 2 * BLOCK)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('mirror-stop-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
            exact(a, 0, 2 * BLOCK)
        assert right.diskseq == seq_b
        assert_pack_reads(sibling, b, 0x32)
    print(f'PASS: held {phase} abandoned; local shutdown and cold live and snapshot exact', flush=True)


def mirror_readback(left, right):
    size = 128 * BLOCK
    pattern = b''.join(bytes([i]) * BLOCK for i in range(size // BLOCK))
    with left.attached('readback-seed') as (disk, _), mmap.mmap(-1, size) as page:
        page[:] = pattern
        assert os.pwritev(disk, [page], 0) == size
        os.fsync(disk)

    saved = {}
    gets = []
    lock = threading.Lock()
    final = threading.Event()
    release = threading.Event()

    class Gateway(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def headers_for(self, status, size):
            self.send_response(status)
            self.send_header('Content-Length', str(size))
            self.end_headers()

        def do_PUT(self):
            assert self.headers['Authorization'].startswith('AWS4-HMAC-SHA256 ')
            assert self.headers['If-None-Match'] == '*'
            length = int(self.headers['Content-Length'])
            assert 0 < length < 2 * size
            body = self.rfile.read(length)
            assert len(body) == length
            assert self.headers['x-amz-content-sha256'] == hashlib.sha256(body).hexdigest()
            with lock:
                code = 412 if self.path in saved else 200
                assert saved.setdefault(self.path, body) == body and len(saved) == 1
            self.headers_for(code, 0)

        def do_GET(self):
            assert self.headers['Authorization'].startswith('AWS4-HMAC-SHA256 ')
            assert self.headers.get('Range') is None
            with lock:
                body = saved[self.path]
                gets.append(self.path)
                attempt = len(gets)
            if attempt == 1:
                # Clean exit and 200, but short; the status is not a body suffix.
                self.headers_for(200, len(body) - 1)
                self.wfile.write(body[:-1])
            elif attempt == 2:
                self.headers_for(200, len(body))
                self.wfile.write(body[:-1] + bytes([body[-1] ^ 1]))
            elif attempt == 3:
                self.headers_for(200, len(body))
                self.wfile.write(body[:-1])
            elif attempt == 4:
                self.headers_for(206, len(body))
                self.wfile.write(body)
            else:
                final.set()
                if release.wait(8):
                    self.headers_for(200, len(body))
                    for i in range(0, len(body), 8191):
                        self.wfile.write(body[i:i + 8191])

    stats = ROOT / 'readback-allocations'
    with tempfile.TemporaryDirectory(prefix='tidefs-mirror-readback-') as credentials, \
            ThreadingHTTPServer(('127.0.0.1', 0), Gateway) as server:
        netrc = Path(credentials) / 'netrc'
        netrc.write_text(f'machine 127.0.0.1 login {secrets.token_hex(16)} password {secrets.token_hex(16)}\n')
        t = threading.Thread(target=server.serve_forever)
        t.start()
        try:
            port = server.server_address[1]
            mirror = ['--s3-region', 'us-east-1', '--s3-mirror', f'http://127.0.0.1:{port}/bucket',
                      '--s3-netrc', netrc]
            with right.attached('readback-sibling', follow=True) as (b, _):
                sibling = installed(right, b, 0x32)
                with left.attached('readback', follow=True, mirror=mirror, pack_bytes=2 * size,
                                   alloc_probe=stats) as (a, log):
                    assert final.wait(15), log.read_text()
                    (path, body), = saved.items()
                    (local,) = left.packs()
                    assert body == local.read_bytes() and path == f'/bucket/{local.name}'
                    assert_pack_reads(local, a, 64, offset=64 * BLOCK)
                    before = time.time_ns()
                    release.set()
                    # Wait for the upload worker to settle before shutting it down.
                    # Successful reaping follows body EOF; wait below for CLI credit.
                    def no_curl():
                        return not any((task / 'children').read_text() for task in
                                       Path(f'/proc/{left.pid}/task').iterdir())
                    until(no_curl, log.read_text)
                    exact(a, 127, 127 * BLOCK)
                    assert_pack_reads(sibling, b, 0x32)
                assert len(gets) == 5, gets
                report = log.read_text()
                expected = f' remote_verified_bytes={len(body) // 1024} KiB remote_failures=4 '
                assert expected in report, report
                with left.attached('readback-cold', readonly=True) as (a, _), mmap.mmap(-1, size) as page:
                    assert os.preadv(a, [page], 0) == size and page[:] == pattern
            stamps = [stamp for stamp, in struct.iter_unpack('=Q', stats.read_bytes())]
            large = sum(stamp >= before for stamp in stamps)
            print(f'exact {len(body)}-byte mirror once after four refusals; '
                  f'allocations >= {size} bytes during final GET: {large}', flush=True)
            if os.environ.get('TIDEFS_TEST_BUFFERED_READBACK') == '1':
                assert large > 0, 'control never allocated a receive buffer'
            else:
                assert large == 0, 'mirror readback allocated a pack-sized buffer'
            print('PASS: observed the expected readback allocation behavior', flush=True)
        finally:
            release.set()
            server.shutdown()
            t.join()


def mirror_overflow(left, right):
    # 11 4 KiB sectors cover 12 canonical 4032-byte chunks. One chunk per pack.
    values = range(0x21, 0x21 + 11)
    with left.attached('overflow-seed') as (a, _):
        for i, value in enumerate(values):
            write(a, value, i * BLOCK)
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    with left.attached('overflow-overwrite') as (a, _):
        write(a, 0x66)
    set_limit(left.project, 100)
    with right.attached('overflow-sibling', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with versity_gateway(True, deferred=True) as (mirror, remote, start), left.attached(
            'overflow', follow=True, crash=True, mirror=mirror, pack_bytes=8192,
        ) as (a, log):
            seq_a = left.diskseq
            packs = until(lambda: left.packs() if len(left.packs()) == 12 else None,
                          log.read_text)
            first, = [p for p in packs if p.read_bytes()[-256:] == bytes([0x66]) * 256]
            # Actual foreground pack reads require the complete installed map.
            assert_pack_reads(first, a, 0x66)
            assert not remote.exists()
            assert quota(left.project) == 25 * BLOCK
            expected = {p.name: p.read_bytes() for p in packs}
            start()
            until(lambda: {p.name for p in remote.glob('*.tpack')} == expected.keys(),
                  lambda: f'only {len(list(remote.glob("*.tpack")))} of {len(expected)} packs mirrored without a new write')
            for name, body in expected.items():
                mirrored_bytes(remote / name, body)
            assert left.packs() == packs and quota(left.project) == 25 * BLOCK
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
            for i, value in enumerate(values):
                exact(a, 0x66 if i == 0 else value, i * BLOCK)
            assert_pack_reads(sibling, b, 0x32)
        with left.attached('overflow-cold', readonly=True) as (a, _):
            for i, value in enumerate(values):
                exact(a, 0x66 if i == 0 else value, i * BLOCK)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('overflow-snapshot', readonly=True) as (a, _):
            for i, value in enumerate(values):
                exact(a, value, i * BLOCK)
        assert right.diskseq == seq_b
        assert_pack_reads(sibling, b, 0x32)
    print('PASS: all twelve packs mirrored after outage without new writes; cold bytes exact', flush=True)


def canonical_slot_reuse(left, right):
    def slots():
        return {entry.name for entry in Path('/sys/class/ublk-char').glob('ublkc[0-9]*')}

    def char_slot(volume):
        return volume.sysfs.name.replace('ublkb', 'ublkc', 1)

    assert not slots(), slots()
    incarnations = set()
    last = 0x21
    with right.attached('slot-sibling') as (b, _):
        sibling = char_slot(right)
        seq = right.diskseq
        assert slots() == {sibling}
        for cut in range(4):
            with left.attached(f'slot-kill-{cut}', crash=True) as (a, _):
                slot = char_slot(left)
                diskseq = left.diskseq
                assert slot != sibling and diskseq != seq and diskseq not in incarnations
                assert slots() == {sibling, slot}, slots()
                incarnations.add(diskseq)
                exact(a, last)
                last += 1
                write(a, last)
                exact(a, last)
            assert {sibling} <= slots() <= {sibling, slot}, slots()
            assert right.diskseq == seq
            exact(b, 0x32)
        with left.attached('slot-cold', readonly=True) as (a, _):
            assert char_slot(left) != sibling
            assert left.diskseq != seq and left.diskseq not in incarnations
            assert slots() == {sibling, char_slot(left)}, slots()
            exact(a, last)
            exact(b, 0x32)
        assert slots() == {sibling}, slots()
        assert right.diskseq == seq
    assert not slots(), slots()
    print('PASS: four canonical owner kills reused control capacity and preserved both volumes', flush=True)


def retry_retirement_header(left, right):
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    gate = ROOT / 'retire-header'
    gate.mkdir()
    attempts = gate / 'attempts'
    with right.attached('retire-header', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with versity_gateway(HEADER_S3) as (mirror, remote), left.attached(
            'retire-header', follow=True, crash=not HEADER_REFUSAL,
            retire_header_gate=gate, mirror=mirror,
        ) as (a, log):
            old = installed(left, a, 0x21)
            seq_a = left.diskseq
            assert quota(left.project) == 4 * BLOCK
            if remote is not None:
                original = old.read_bytes()
                mirrored_bytes(remote / old.name, original)
            (gate / 'old').symlink_to(old)
            with old.open('r+b' if HEADER_REFUSAL else 'rb') as pin:
                before = os.fstat(pin.fileno())
                write(a, 0x45)
                until(attempts.exists, log.read_text)
                exact(a, 0x45)
                try:
                    until(lambda: attempts.read_bytes().count(b'EIO\n') >= 3,
                          lambda: f'no live header retry: {attempts.read_bytes()!r}; {log.read_text()}')
                    assert left.packs() == {old} and quota(left.project) == 4 * BLOCK
                    assert os.fstat(pin.fileno()).st_nlink == 1
                    if remote is not None:
                        assert list(remote.glob('*.tpack')) == [remote / old.name]
                    assert_pack_reads(sibling, b, 0x32)
                    assert attempts.read_bytes().count(b'EIO\n') <= 4, 'retry loop did not back off'
                    if HEADER_REFUSAL:
                        first = os.pread(pin.fileno(), 1, 0)
                        assert len(first) == 1
                        assert os.pwrite(pin.fileno(), bytes([first[0] ^ 1]), 0) == 1
                        os.fsync(pin.fileno())
                finally:
                    (gate / 'release').touch()
                if HEADER_REFUSAL:
                    until(lambda: b'READ\n' in attempts.read_bytes(), log.read_text)
                    after = old.stat()
                    assert before.st_ino == after.st_ino and after.st_nlink == 1
                    assert left.packs() == {old} and quota(left.project) == 4 * BLOCK
                else:
                    until(lambda: not old.exists(), log.read_text)
                    assert os.fstat(pin.fileno()).st_nlink == 0
                    assert not left.packs() and quota(left.project) == 4 * BLOCK
                exact(a, 0x45)
            if not HEADER_REFUSAL:
                successor = installed(left, a, 0x45, old)
                assert left.packs() == {successor} and quota(left.project) == 4 * BLOCK
                if remote is not None:
                    assert (remote / old.name).read_bytes() == original
                    mirrored_bytes(remote / successor.name, successor.read_bytes())
                    print('PASS: S3 contains both exact objects after local physical quota reuse', flush=True)
                print('PASS: exact header retry enabled new allocation on the original device', flush=True)
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
        if HEADER_REFUSAL:
            assert left.packs() == {old} and quota(left.project) == 4 * BLOCK
            assert 'auxiliary pack retirements refused: 1' in log.read_text(), log.read_text()
            assert ' retired=0 ' in log.read_text(), log.read_text()
            print('PASS: completed header mismatch refused unlink and charged no retirement', flush=True)
        else:
            assert left.packs() == {successor}, 'the owner must be killed, not drained'
        with left.attached('retire-header-cold', readonly=True) as (a, _):
            exact(a, 0x45)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('retire-header-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
        assert right.diskseq == seq_b
        assert_pack_reads(sibling, b, 0x32)
    print('PASS: cold live data and snapshot exact; sibling served continuously', flush=True)


def retry_failed_link_sync(left, right):
    snapshot = left.target + '@' + '1a' * 16
    sp.run([CLI, 'snapshot', 'create', snapshot, *left.common], check=True, timeout=30)
    gate = ROOT / 'link-sync'
    gate.mkdir()
    with right.attached('link-sync', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        seq_b = right.diskseq
        with versity_gateway(LINK_SYNC_S3) as (mirror, remote), left.attached(
            'link-sync', follow=True, crash=True, link_sync_gate=gate, mirror=mirror,
            link_readback=LINK_READBACK,
        ) as (a, log):
            seq_a = left.diskseq
            until((gate / 'entered').exists, log.read_text)
            failed, = left.packs()
            assert quota(left.project) == 4 * BLOCK
            with failed.open('rb') as pin:
                before = os.fstat(pin.fileno())
                assert before.st_nlink == 1 and before.st_blocks * 512 == 3 * BLOCK
                exact(a, 0x21)
                write(a, 0x45)
                exact(a, 0x45)
                if remote is not None:
                    assert not list(remote.glob('*.tpack'))
                (gate / 'release').touch()
                if LINK_READBACK:
                    until((gate / 'readback-eio').exists, log.read_text)
                    print('injected EIO in the first synced pack body readback', flush=True)
                until(lambda: not failed.exists(),
                      lambda: f'failed linked pack did not retire on the live attachment: {log.read_text()}')
                assert os.fstat(pin.fileno()).st_nlink == 0
                assert not left.packs() and quota(left.project) == 4 * BLOCK
                if remote is not None:
                    assert not list(remote.glob('*.tpack'))
                exact(a, 0x45)
                assert_pack_reads(sibling, b, 0x32)
            successor = installed(left, a, 0x45, failed)
            assert left.packs() == {successor} and quota(left.project) == 4 * BLOCK
            assert (left.diskseq, right.diskseq) == (seq_a, seq_b)
            if remote is not None:
                mirrored_bytes(remote / successor.name, successor.read_bytes())
                assert list(remote.glob('*.tpack')) == [remote / successor.name]
                print('PASS: no S3 object for the failed inode; exact replacement mirrored', flush=True)
            print('PASS: failed pack retired and replacement allocated on the same ublk', flush=True)
        assert left.packs() == {successor}, 'the owner must be killed, not drained'
        with left.attached('link-sync-live', readonly=True) as (a, _):
            exact(a, 0x45)
        sp.run([CLI, 'snapshot', 'rollback', snapshot, *left.common], check=True, timeout=30)
        with left.attached('link-sync-snapshot', readonly=True) as (a, _):
            exact(a, 0x21)
        assert right.diskseq == seq_b
        assert_pack_reads(sibling, b, 0x32)
    print('PASS: separate cold live and snapshot recovery; exact uninterrupted sibling', flush=True)


def mirror_growth(left, right, mirror, remote_state):
    gate = ROOT / 'mirror-edquot'
    gate.mkdir()
    tail = 2 * BLOCK
    control = os.environ.get('TIDEFS_TEST_MIRROR_GROWTH_CONTROL') == '1'
    with left.attached('mirror-growth', follow=True, gate=gate, mirror=mirror) as (a, alog), \
            right.attached('mirror-growth-sibling', follow=True) as (b, _):
        head = installed(left, a, 0x21)
        sibling = installed(right, b, 0x32)
        seq = left.diskseq, right.diskseq
        inode = head.stat().st_ino
        body = head.read_bytes()
        original = f'/bucket/{head.name}'
        until(lambda: remote_state() == ({original: body}, 1), alog.read_text)
        try:
            write(a, 0x42, tail)
            until((gate / 'refused').exists, alog.read_text)
            assert left.packs() == {head} and quota(21) == 4 * BLOCK
            (gate / 'release').touch()
            if control:
                until(lambda: not head.exists(), alog.read_text)
            until((gate / 'retry-refused').exists, alog.read_text)
            assert remote_state() == ({original: body}, 1), 'an incomplete view attempted a mirror PUT'
            if not control:
                assert left.packs() == {head} and head.stat().st_ino == inode and quota(21) == 4 * BLOCK
                assert_pack_reads(head, a, 0x21)
            exact(a, 0x21)
            exact(a, 0x42, tail)
            assert_pack_reads(sibling, b, 0x32)
        finally:
            (gate / 'release').touch()
        set_limit(21, 28)

        def mirrored():
            packs = left.packs()
            images, _ = remote_state()
            if len(packs) != 2 or not all(images.get(f'/bucket/{p.name}') == p.read_bytes() for p in packs):
                return None
            return packs

        packs = until(mirrored, alog.read_text)
        first = pack_at(left, 0x21)
        if not control:
            assert first == head and first.stat().st_ino == inode
            assert set(remote_state()[0]) == {f'/bucket/{p.name}' for p in packs}
        second, = packs - {first}
        assert_pack_reads(first, a, 0x21)
        assert_pack_reads(second, a, 0x42, tail)
        assert_pack_reads(sibling, b, 0x32)
        assert (left.diskseq, right.diskseq) == seq and quota(21) == 7 * BLOCK
    report = alog.read_text()
    assert re.search(r' quota_bypasses=(?:[2-9]|[1-9]\d+) error=None', report), report
    assert ' remote_failures=0 ' in report and not left.packs() and not right.packs(), report
    for v, value in ((left, 0x21), (right, 0x32)):
        with v.attached('mirror-growth-reopen', readonly=True) as (disk, _):
            exact(disk, value)
            if v is left:
                exact(disk, 0, BLOCK)
                exact(disk, 0x42, tail)
    print(f'PASS: mirrored growth {"retired" if control else "kept"} the unchanged inode; '
          'incomplete new cut stayed local; same device and cold members exact', flush=True)


def mirror_quota_retry(left, right, mirror, state, first_get, release_get):
    control = os.environ.get('TIDEFS_TEST_MIRROR_QUOTA_CONTROL') == '1'
    with left.attached('mirror-quota', follow=True, mirror=mirror, quota_identity='21:24601',
                       quota_max_kib='16:32') as (a, log), \
            right.attached('mirror-quota-sibling', follow=True) as (b, _):
        sibling = installed(right, b, 0x32)
        head = installed(left, a, 0x21)
        ino = head.stat().st_ino
        seq = left.diskseq, right.diskseq
        url = f'/bucket/{head.name}'
        body = head.read_bytes()
        assert first_get.wait(12), log.read_text()
        assert state() == ({url: body}, 1, 1)
        try:
            set_limit(21, 28)
            assert project_charge(21) == (28, 4 * BLOCK)
            release_get.set()
            if control:
                until(lambda: state()[1:] == (2, 2), log.read_text)
            else:
                deadline = time.monotonic() + 2.0
                while time.monotonic() < deadline:
                    exact(a, 0x21)
                    exact(b, 0x32)
                    assert state() == ({url: body}, 1, 1), 'retry sent a request above the admitted ceiling'
                    time.sleep(0.025)
            assert head.stat().st_ino == ino and (left.diskseq, right.diskseq) == seq
            assert_pack_reads(head, a, 0x21)
            assert_pack_reads(sibling, b, 0x32)
        finally:
            set_limit(21, 16)
        until(lambda: state()[1:] == (2, 2), log.read_text)
        assert state()[0] == {url: body} and head.stat().st_ino == ino
    log = log.read_text()
    assert ' remote_verified_bytes=12 KiB ' in log, log
    assert ' remote_retry_pending=0 ' in log, log
    refused = 'hard quotas exceed declared ceilings: project 28/16 KiB, group 32/32 KiB'
    assert (refused in log) != control, log
    assert not left.packs() and not right.packs()
    for vol, value in ((left, 0x21), (right, 0x32)):
        with vol.attached('mirror-quota-reopen', readonly=True) as (disk, _):
            exact(disk, value)
    print(f'PASS: deferred mirror {"sent" if control else "refused"} above its hard ceiling; '
          'local and sibling packs and cold member reads exact', flush=True)


def mirror_capacity(left, right):
    objects = {}
    puts, gets = [], []
    lock = threading.Lock()
    first_get, release_get = threading.Event(), threading.Event()

    class Gateway(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def reply(self, status, body=b''):
            self.send_response(status)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_PUT(self):
            assert self.path.startswith('/bucket/') and self.path.endswith('.tpack')
            assert self.headers['Authorization'].startswith('AWS4-HMAC-SHA256 ')
            assert self.headers['If-None-Match'] == '*'
            length = int(self.headers['Content-Length'])
            assert 0 < length <= 3 * BLOCK
            body = self.rfile.read(length)
            assert len(body) == length
            with lock:
                puts.append(self.path)
                if self.path in objects:
                    self.reply(412)
                    return
                objects[self.path] = body
            self.reply(200)

        def do_GET(self):
            assert self.headers['Authorization'].startswith('AWS4-HMAC-SHA256 ')
            with lock:
                body = objects.get(self.path)
                gets.append(self.path)
                first = len(gets) == 1
            if MIRROR_QUOTA_RETRY and first:
                first_get.set()
                if release_get.wait(15):
                    self.reply(404)
            elif body is None:
                self.reply(404)
            else:
                self.reply(200, body)

    with tempfile.TemporaryDirectory(prefix='tidefs-mirror-') as credentials, \
            ThreadingHTTPServer(('127.0.0.1', 0), Gateway) as server:
        netrc = Path(credentials) / 'netrc'
        netrc.write_text(f'machine 127.0.0.1 login {secrets.token_hex(16)} password {secrets.token_hex(16)}\n')
        t = threading.Thread(target=server.serve_forever)
        t.start()
        try:
            port = server.server_address[1]
            mirror = ['--s3-region', 'us-east-1', '--s3-mirror', f'http://127.0.0.1:{port}/bucket',
                      '--s3-netrc', netrc]
            if MIRROR_QUOTA_RETRY:
                def state():
                    with lock:
                        return objects.copy(), len(puts), len(gets)
                mirror_quota_retry(left, right, mirror, state, first_get, release_get)
                return
            if MIRROR_GROWTH:
                def remote_state():
                    with lock:
                        return objects.copy(), len(puts)
                mirror_growth(left, right, mirror, remote_state)
                return
            # Disjoint ranges materialize two packs. Only the first fits in
            # this project, even in the absence of an installed stale map.
            with left.attached('mirror-seed') as (disk, _):
                write(disk, 0x42, 2 * BLOCK)
            with left.attached('mirror-capacity', follow=True, mirror=mirror) as (a, alog), \
                    right.attached('mirror-sibling', follow=True) as (b, blog):
                old_b = installed(right, b, 0x32)
                seq = left.diskseq, right.diskseq
                # The worker must actually stage and then retire a partial
                # prefix under EDQUOT; observe this twice before raising it.
                import ctypes
                api = ctypes.CDLL(None, use_errno=True)
                watch = api.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
                assert watch >= 0
                try:
                    assert api.inotify_add_watch(watch, os.fsencode(left.directory), 0x100 | 0x200) >= 0
                    retired = 0

                    def pressure_retries():
                        nonlocal retired
                        exact(a, 0x21)
                        exact(a, 0x42, 2 * BLOCK)
                        try:
                            data = os.read(watch, 4096)
                        except BlockingIOError:
                            return retired >= 2
                        i = 0
                        while i < len(data):
                            mask = int.from_bytes(data[i+4:i+8], sys.byteorder)
                            n = int.from_bytes(data[i+12:i+16], sys.byteorder)
                            name = data[i+16:i+16+n].rstrip(b'\0')
                            retired += bool(mask & 0x200 and name.endswith(b'.tpack'))
                            i += 16 + n
                        return retired >= 2

                    until(pressure_retries, alog.read_text)
                finally:
                    os.close(watch)
                with lock:
                    assert not puts, f'uploaded {len(puts)} objects for incomplete copies'
                set_limit(21, 40)
                def mirrored():
                    local = left.packs()
                    with lock:
                        if len(local) != 2 or len(puts) != 2 or len(objects) != 2:
                            return False
                        return all(objects.get(f'/bucket/{p.name}') == p.read_bytes() for p in local)
                until(mirrored, alog.read_text)
                first = pack_at(left, 0x21)
                (second,) = left.packs() - {first}
                assert_pack_reads(first, a, 0x21)
                assert_pack_reads(second, a, 0x42, 2 * BLOCK)
                assert_pack_reads(old_b, b, 0x32)
                assert (left.diskseq, right.diskseq) == seq
            report = alog.read_text()
            assert re.search(r' quota_bypasses=(?:[2-9]|[1-9]\d+) error=None', report), report
            assert ' remote_failures=0 ' in report and not left.packs(), report
            for v, value in ((left, 0x21), (right, 0x32)):
                with v.attached('mirror-reopen', readonly=True) as (disk, _):
                    exact(disk, value)
                    if v is left:
                        exact(disk, 0x42, 2 * BLOCK)
            print('PASS: incomplete packs never mirrored; same root installed two exact objects on ublk', flush=True)
        finally:
            server.shutdown()
            t.join()


def set_limit(project, kib):
    sp.run([ROOT / 'quota', DEVICE, str(project), str(kib)], check=True, timeout=10)


def pack_start_refusal(volume):
    gate = ROOT / 'queue-refusal'
    gate.mkdir()
    log = ROOT / 'queue-refused.log'
    before = project_charge(volume.project)
    assert before == (16, BLOCK) and not volume.packs(), before
    with log.open('x') as out, sp.Popen([
        CLI, 'block', 'attach', volume.target, '--minimum-generation', str(volume.floor),
        '--queue-depth', '8', *volume.common, '--pack-follow', '--pack-copy-dir',
        volume.directory, '--pack-bytes', '12288',
    ], stdout=out, stderr=sp.STDOUT, env=dict(
        os.environ, LD_PRELOAD=str(ROOT / 'refuse-queue-open.so'),
        TIDEFS_TEST_QUEUE_GATE=str(gate),
    )) as child:
        try:
            ready = gate / 'ready'
            until(ready.is_file, log.read_text)
            queue = Path(ready.read_text().strip())
            assert queue.name == 'ublkc0' and queue.is_char_device()
            assert not Path('/sys/class/block/ublkb0').exists()
            # Leave time for the worker if it began before START_DEV. Record
            # an early link even if it is later removed on the error path.
            deadline = time.monotonic() + 2
            early_packs = set()
            while time.monotonic() < deadline and child.poll() is None:
                early_packs |= volume.packs()
                if early_packs:
                    break
                time.sleep(0.02)
            charged = project_charge(volume.project)
        finally:
            (gate / 'refuse').touch()
            try:
                status = child.wait(timeout=10)
            except sp.TimeoutExpired:
                child.kill()
                child.wait(timeout=10)
                raise
        assert status == 1, (status, log.read_text())
    assert 'tidefs ublk carrier: serving ' not in log.read_text(), log.read_text()
    until(lambda: not Path('/sys/class/ublk-char/ublkc0').exists(), log.read_text)
    assert not list(Path('/sys/class/block').glob('ublkb*'))
    after = project_charge(volume.project)
    print(f'queue refused; project before={before} while_held={charged} after={after}; '
          f'early_packs={len(early_packs)} remaining={len(volume.packs())}', flush=True)
    assert not early_packs and not volume.packs() and before == charged == after

    with volume.attached('queue-retry', follow=True) as (disk, _):
        old = installed(volume, disk, 0x21)
        seq = volume.diskseq
        write(disk, 0x96)
        installed(volume, disk, 0x96, old=old)
        assert volume.diskseq == seq and quota(volume.project) == 4 * BLOCK
    assert not volume.packs() and project_charge(volume.project) == before
    with volume.attached('queue-retry-cold', readonly=True) as (disk, _):
        exact(disk, 0x96)
    print('PASS: late refusal allocated nothing; fresh carrier reused quota and reopened exact', flush=True)


left, right = Volume('a', '07', 21), Volume('b', '09', 21 if SHARED or SHARED_INODES or ANONYMOUS or CONTRACT else 22)
for v, value in ((left, 0x21), (right, 0x32)):
    with v.attached('seed') as (disk, _):
        offset = 2 * BLOCK if HOLE_REFILL and v is left else 0
        write(disk, value, offset)
        exact(disk, value, offset)
        if (REUSE or PREFIX or FIRST_PREFIX or DETACH_REFUSE or LIVE_REFUSAL_DETACH or UNLINK_REFUSAL_DETACH) and v is left:
            write(disk, 0x42, 2 * BLOCK)
            exact(disk, 0x42, 2 * BLOCK)
        if REMOVED_PACK and v is left:
            write(disk, 0x42, 4 * BLOCK)
            exact(disk, 0x42, 4 * BLOCK)

if INTERRUPT:
    interrupted_wait(left, right)
    sys.exit(0)

if MIRROR_READBACK:
    mirror_readback(left, right)
    sys.exit(0)

if MIRROR_STOP:
    mirror_stop(left, right)
    sys.exit(0)

if MIRROR_OVERFLOW:
    mirror_overflow(left, right)
    sys.exit(0)

if MIRROR_PAYLOAD:
    mirror_verified_payload(left, right)
    sys.exit(0)

if PREFIX:
    readonly_prefix(left, right)
    sys.exit(0)

if READONLY_UNLINK:
    readonly_unlink(left, right)
    sys.exit(0)

if PACK_START:
    pack_start_refusal(left)
    sys.exit(0)

if SLOT_REUSE:
    canonical_slot_reuse(left, right)
    sys.exit(0)

if READONLY_TIER:
    readonly_tier(left, right)
    sys.exit(0)

if STAGE_EIO:
    anonymous_io_failure(left, right)
    sys.exit(0)

if ANONYMOUS:
    anonymous_stage(left, right)
    sys.exit(0)

if BUSY:
    busy_directory(left, right)
    sys.exit(0)

if LINK_SYNC:
    retry_failed_link_sync(left, right)
    sys.exit(0)

if RETIRE_HEADER:
    retry_retirement_header(left, right)
    sys.exit(0)

if NODE_QUOTA_LOSS:
    node_quota_loss(left, right)
    sys.exit(0)

if NODE_POLICY:
    node_custody_policy(left, right)
    sys.exit(0)

if NODE_CUSTODY:
    node_custody(left, right)
    sys.exit(0)

if CUSTODY:
    custody_limit(left, right)
    sys.exit(0)

if RETIRE_SYNC:
    retry_retirement_sync(left, right)
    sys.exit(0)

if DETACH_REFUSE:
    detach_refusal(left, right)
    sys.exit(0)

if LIVE_REFUSAL_DETACH:
    live_refusal_detach(left, right)
    sys.exit(0)

if UNLINK_REFUSAL_DETACH:
    unlink_refusal_detach(left, right)
    sys.exit(0)

if SHARED:
    shared_project(left, right)
    sys.exit(0)

if SHARED_INODES:
    shared_inode_quota(left, right)
    sys.exit(0)

if CONTRACT:
    contract_shared_project(left, right)
    sys.exit(0)

if LAYERED:
    layered_quota(left, right)
    sys.exit(0)

if HARD_LIMITS:
    hard_limits(left, right)
    sys.exit(0)

if LIVE_HARD_LIMITS:
    live_hard_limits(left, right)
    sys.exit(0)

if PAYLOAD_FAULT:
    payload_sector_fault(left, right)
    sys.exit(0)

if WRONG_INODE_READ:
    with left.attached('inode-substitution-neighbor', follow=True) as (disk, _):
        neighbor = installed(left, disk, 0x21)
        seq = left.diskseq
        wrong_inode_read(right, 0x32)
        assert left.diskseq == seq and left.packs() == {neighbor}
        assert_pack_reads(neighbor, disk, 0x21)
    with left.attached('inode-substitution-neighbor-reopen', readonly=True) as (disk, _):
        exact(disk, 0x21)
    print('PASS: sibling retained its verified pack and reopened exact member bytes', flush=True)
    sys.exit(0)

if QUOTA_OWNER:
    quota_owner(left, right)
    sys.exit(0)

if RECEIPT_QUOTA_OWNER:
    receipt_quota_owner(left, right)
    sys.exit(0)

if RECEIPT_QUOTA_LIMIT or RECEIPT_QUOTA_CHARGE:
    receipt_quota_change(left, right, change_charge=RECEIPT_QUOTA_CHARGE)
    sys.exit(0)

if INSTALL_PACK_CHARGE:
    install_pack_charge(left, right)
    sys.exit(0)

if RETIRE_QUOTA_OWNER or RETIRE_QUOTA_CHARGE:
    retire_quota_owner(left, right, change_charge=RETIRE_QUOTA_CHARGE)
    sys.exit(0)

if LIVE_QUOTA_OWNER:
    live_quota_owner(left, right)
    sys.exit(0)

if STAGE_QUOTA_IDENTITY:
    stage_quota_identity(left, right)
    sys.exit(0)

if IDENTITY:
    quota_identity(left, right)
    sys.exit(0)

if MIRROR:
    mirror_capacity(left, right)
    sys.exit(0)

if FULL:
    full_tier(left, right)
    sys.exit(0)

if LINK_SPACE:
    link_space(left, right)
    sys.exit(0)

if REMOVED_PACK:
    follow_removed_pack(left, right)
    sys.exit(0)

if SHORT_REUSE:
    follow_reuse_short(left, right)
    sys.exit(0)

if REUSE:
    follow_reuse(left, right)
    sys.exit(0)

if HOLE_REFILL:
    hole_refill(left, right)
    sys.exit(0)

if GROWTH_REFUSAL:
    growth_refusal(left, right)
    sys.exit(0)

if FIRST_PREFIX:
    first_prefix(left, right)
    sys.exit(0)

if RACE:
    quota_publication_race(left, right)
    sys.exit(0)

assert (quota(21), quota(22)) == (4096, 4096)
with contextlib.ExitStack() as pins, \
        left.attached('follow', follow=True) as (a, alog), \
        right.attached('follow', follow=True) as (b, blog):
    old_a = installed(left, a, 0x21)
    old_b = installed(right, b, 0x32)
    assert (quota(21), quota(22)) == (16384, 16384)
    pinned_left = pins.enter_context(old_a.open('rb'))
    write(a, 0x45)
    # Verify a real failed allocation without inferring it from a wait.
    # The worker's exact error is collected on clean detach; the usage and
    # name checks here cover the interval while it is still attached.
    with old_b.open('rb') as pinned:
        write(b, 0x56)
        new_b = installed(right, b, 0x56, old_b)
        until(lambda: not old_b.exists(), blog.read_text)
        assert right.packs() == {new_b}
        # A confirmed unlink is not physical allocation credit while another
        # descriptor holds the inode. Project accounting must count both.
        assert os.fstat(pinned.fileno()).st_nlink == 0
        assert quota(22) == 28672
    until(lambda: quota(22) == 16384, blog.read_text)
    until(lambda: not old_a.exists(), alog.read_text)
    assert os.fstat(pinned_left.fileno()).st_nlink == 0
    for _ in range(20):
        exact(a, 0x45)
        exact(b, 0x56)
        assert not left.packs() and quota(21) == 4 * BLOCK
        assert quota(22) == 16384
        time.sleep(0.03)
    print('16 KiB project retired its stale pack; sibling replaced its 12 KiB pack', flush=True)
    print('Sibling charged 28 KiB with old inode open, 16 KiB after close', flush=True)
assert 'Disk quota exceeded' in alog.read_text(), alog.read_text()
assert ' retired=1 ' in alog.read_text(), alog.read_text()
assert ' retired=2 ' in blog.read_text() and ' error=None' in blog.read_text(), blog.read_text()
assert not left.packs() and not right.packs()
assert (quota(21), quota(22)) == (4096, 4096)
for v, value in ((left, 0x45), (right, 0x56)):
    with v.attached('reopen', readonly=True) as (disk, _):
        exact(disk, value)
print('PASS: EDQUOT isolated to auxiliary copies; both authoritative members reopened exact', flush=True)

# Leave a complete old-session pack occupying the only allocation. Its bytes
# still match the authoritative block at the next attach, so content equality
# alone cannot explain why the new owner refuses to read or retire it.
with right.attached('neighbor', follow=True) as (b, neighbor_log):
    old_b = installed(right, b, 0x56)
    neighbor_seq = right.diskseq
    with left.attached('cut', follow=True, crash=True) as (a, cut_log):
        stranded = installed(left, a, 0x45)
        stranded_ino = stranded.stat().st_ino
        stranded_bytes = stranded.read_bytes()
        assert len(stranded_bytes) == 3 * BLOCK and quota(21) == 4 * BLOCK
        old_seq = left.diskseq
    assert 'auxiliary pack reads=' not in cut_log.read_text(), cut_log.read_text()
    assert left.packs() == {stranded} and quota(21) == 4 * BLOCK
    with left.attached('full-restart', follow=True) as (a, restart_log):
        assert left.diskseq > old_seq
        exact(a, 0x45)
        write(b, 0x67)
        new_b = installed(right, b, 0x67, old_b)
        until(lambda: not old_b.exists(), neighbor_log.read_text)
        assert right.packs() == {new_b} and right.diskseq == neighbor_seq
        exact(a, 0x45)
        write(a, 0x78)
        exact(a, 0x78)
        exact(b, 0x67)
    report = restart_log.read_text()
    assert 'auxiliary pack reads=0 ' in report and ' retired=0 ' in report, report
    assert 'Disk quota exceeded' in report, report
    assert left.packs() == {stranded} and quota(21) == 4 * BLOCK
    assert stranded.stat().st_ino == stranded_ino and stranded.read_bytes() == stranded_bytes
assert not right.packs() and quota(22) == BLOCK
assert ' retired=2 ' in neighbor_log.read_text() and ' error=None' in neighbor_log.read_text()
for v, value in ((left, 0x78), (right, 0x67)):
    with v.attached('final-reopen', readonly=True) as (disk, _):
        exact(disk, value)
assert left.packs() == {stranded} and quota(21) == 4 * BLOCK
assert stranded.stat().st_ino == stranded_ino and stranded.read_bytes() == stranded_bytes
print('PASS: a new carrier bypassed a full stale project; sibling refreshed and both members reopened exact', flush=True)


set_limit(22, 16)
with left.attached('recovery-guard', readonly=True) as (a, _), right.attached('quota-recovery', follow=True) as (b, log):
    old = installed(right, b, 0x67)
    seq = right.diskseq
    with old.open('rb') as pinned:
        write(b, 0x89)
        until(lambda: not old.exists(), log.read_text)
        assert os.fstat(pinned.fileno()).st_nlink == 0
        assert not right.packs() and quota(22) == 4 * BLOCK
        exact(a, 0x78)
        exact(b, 0x89)
    new = installed(right, b, 0x89, old)
    assert right.packs() == {new} and quota(22) == 4 * BLOCK
    assert right.diskseq == seq
    exact(a, 0x78)
    exact(b, 0x89)
report = log.read_text()
assert ' retired=2 ' in report and re.search(r' quota_bypasses=[1-9]\d* error=None', report), report
assert not right.packs() and quota(22) == BLOCK
with right.attached('quota-recovery-reopen', readonly=True) as (b, _):
    exact(b, 0x89)
print('PASS: an unlinked pack stayed charged until close; the same root fit without a write', flush=True)

set_limit(22, 40)
wrong_inode_read(right, 0x89)
