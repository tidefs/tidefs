#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold the pinned pre-selector member sync and observe disjoint FUSE writers."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import select
import shutil
import signal
import subprocess as sp
import sys
import tempfile
import time

from summarize_trace import load

RAW_CHOICE_BYTES = 216

BASE = Path('/run/tidefs')
PINNED_CLI = 'eae05464f94745824e898bb0ab72585b0afe8a0868216143464ebf5151e9bbd9'
PINNED_PROVIDER = 'aa18372d7502d860bdffd09dd13acbe86ef0727d7199e848e1ce32f9c97b93dc'
CHOICES = (282624, 286720)
DATA = {name: hashlib.shake_256(name.encode()).digest(65536) for name in ('a', 'b', 'c', 'peer', 'guard')}


def actor(path, name, hold_at):
    if hold_at == 'open':
        print('before_open', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
    with path.open('r+b', buffering=0) as f:
        print('open', flush=True)
        if hold_at == 'write':
            assert sys.stdin.buffer.read(1) == b'g'
        assert f.write(DATA[name]) == len(DATA[name])
        print('write', flush=True)
        if hold_at == 'fsync':
            assert sys.stdin.buffer.read(1) == b'g'
        os.fsync(f.fileno())
    print('sync_and_close', flush=True)


def command(*args, **kwargs):
    return sp.run(args, check=True, timeout=20, **kwargs)


def until(test, child, seconds=10):
    deadline = time.monotonic() + seconds
    while not test():
        if child.poll() is not None or time.monotonic() >= deadline:
            raise AssertionError(f'wait failed for pid {child.pid}: rc={child.poll()}')
        time.sleep(.025)


def want(child, text):
    assert select.select([child.stdout], [], [], 10)[0], text
    assert child.stdout.readline() == text.encode() + b'\n', (text, child.poll())


def go(child):
    child.stdin.write(b'g')
    child.stdin.flush()


def mounted(path):
    return sp.run(['findmnt', '-rn', '-M', path], stdout=sp.DEVNULL, timeout=5).returncode == 0


class Pool:
    def __init__(self, base, cli, env):
        base.mkdir()
        self.cli, self.env = cli, env
        self.name = f'qadependency{secrets.token_hex(5)}'
        self.point = base / 'mount'
        self.member = base / 'member'
        self.log = base / 'owner.log'
        self.owner = None
        self.point.mkdir()
        with self.member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 512 << 20)
        self.ctl('create', self.name, '--no-mount', '--file-devices', '--devices', self.member)

    def ctl(self, *args):
        command(self.cli, 'pool', *args, env=self.env)

    def mount(self, *, extra=None, read_only=False):
        flags = ['--read-only'] if read_only else []
        with self.log.open('ab') as log:
            self.owner = sp.Popen([self.cli, 'pool', 'mount', self.name, self.point,
                                   '--options', 'noatime', *flags, '--devices', self.member],
                                  env={**self.env, **(extra or {})}, stdout=log, stderr=log)
        until(lambda: mounted(self.point), self.owner)

    def seed(self, names):
        for name in names:
            (self.point / name).touch(exist_ok=False)
        with (self.point / 'guard').open('xb') as f:
            f.write(DATA['guard'])
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(self.point, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def choices(self):
        with self.member.open('rb', buffering=0) as f:
            return [os.pread(f.fileno(), RAW_CHOICE_BYTES, offset) for offset in CHOICES]

    def kill(self):
        if self.owner is not None and self.owner.poll() is None:
            self.owner.kill()
            assert self.owner.wait(timeout=10) == -signal.SIGKILL
        if mounted(self.point):
            command('umount', '--lazy', '--no-canonicalize', self.point)

    def check_reopen(self, expected):
        self.mount(read_only=True)
        assert 'ro' in command('findmnt', '-rn', '-M', self.point, '-o', 'OPTIONS',
                               capture_output=True, text=True).stdout.strip().split(',')
        for _ in range(2):
            for name, value in {'guard': DATA['guard'], **expected}.items():
                assert (self.point / name).read_bytes() == value, name
        self.ctl('export', self.name)
        assert self.owner.wait(timeout=10) == 0


def run(args):
    assert os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert command('findmnt', '-rn', '-M', BASE, '-o', 'FSTYPE', capture_output=True,
                   text=True).stdout.strip() == 'tmpfs' and not any(BASE.iterdir())
    for binary, expected in ((args.cli, PINNED_CLI), (args.provider, PINNED_PROVIDER)):
        assert hashlib.sha256(binary.read_bytes()).hexdigest() == expected, binary
    args.output.mkdir(mode=0o700)
    hold = args.output.resolve()
    root = Path(tempfile.mkdtemp(prefix='qa-dependency-hold-', dir='/var/tmp'))
    env = {key: value for key, value in os.environ.items()
           if key != 'LD_PRELOAD' and not key.startswith(('TIDEFS_TEST_', 'TIDEFS_QA_'))}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE='65536',
               TIDEFS_TEST_DETACHED_FILE_WRITES='1', TIDEFS_TEST_DEFER_SELECTOR='1',
               TIDEFS_TEST_CLEAN_FILE_FLUSH='1', TIDEFS_FUSE_OP_DIAGNOSTICS='1')
    provider, pools, actors = None, [], []

    def start_actor(pool, name, stop):
        child = sp.Popen([sys.executable, __file__, 'actor', pool.point / name, name, stop],
                         stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
        actors.append(child)
        return child

    def finished(child, expected=True):
        out, err = child.communicate(timeout=10)
        assert (child.returncode == 0) == expected, (out, err)
        if expected:
            assert b'sync_and_close\n' in out.splitlines(keepends=True), (out, err)

    try:
        shim = root / 'trace.so'
        command('cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', '-o', shim,
                Path(__file__).with_name('trace.c'), '-ldl')
        directory = BASE / 'foreground-io'
        directory.mkdir(mode=0o700)
        provider = sp.Popen([args.provider, directory, '2', '2'], env=env)
        until(lambda: all((directory / lane).is_socket() for lane in ('read', 'write')), provider)
        a, peer = [Pool(root / name, args.cli, env) for name in ('a', 'peer')]
        pools.extend((a, peer))
        a.mount(extra=dict(LD_PRELOAD=str(shim), TIDEFS_QA_MEMBER=str(a.member),
                           TIDEFS_QA_TRACE=str(hold / 'owner.bin'), TIDEFS_QA_SYNC_STACKS=str(hold / 'owner.stacks'),
                           TIDEFS_QA_SYNC_HOLD_ARM=str(hold / 'arm'), TIDEFS_QA_SYNC_HOLD_ENTERED=str(hold / 'entered'),
                           TIDEFS_QA_SYNC_HOLD_RELEASE=str(hold / 'release'),
                           TIDEFS_QA_SYNC_HOLD_PATH_PC='7e3ebd', TIDEFS_QA_SYNC_HOLD_SYNC_PC='860955'))
        peer.mount()
        a.seed(('a', 'b', 'c'))
        peer.seed(('peer',))
        prior = a.choices()
        assert prior[0] == prior[1] and any(prior[0])
        b_writer = start_actor(a, 'b', 'write')
        c_writer = start_actor(a, 'c', 'open')
        want(b_writer, 'open')
        want(c_writer, 'before_open')
        a_writer = start_actor(a, 'a', 'fsync')
        want(a_writer, 'open')
        want(a_writer, 'write')
        (hold / 'arm').touch()
        go(a_writer)
        until((hold / 'entered').exists, a_writer)
        assert a.choices() == prior
        held_ns = time.monotonic_ns()
        go(b_writer)
        go(c_writer)
        peer_writer = start_actor(peer, 'peer', 'none')
        finished(peer_writer)
        for child in (b_writer, c_writer):
            stack = Path(f'/proc/{child.pid}/stack')
            until(lambda: 'fuse_simple_request' in stack.read_text(), child)
            (hold / f'kernel-{child.pid}.txt').write_text(stack.read_text())
        assert not select.select([c_writer.stdout, b_writer.stdout, a_writer.stdout], [], [], .2)[0]
        assert a.choices() == prior
        for start, end, unique, inode, caller, length, result, kind, opcode in load(hold / 'owner.bin'):
            assert not (kind == 1 and end >= held_ns and caller in (b_writer.pid, c_writer.pid))
        if args.arm == 'cut':
            a.kill()
            for child in (a_writer, b_writer, c_writer):
                finished(child, expected=False)
            assert a.choices() == prior
        else:
            (hold / 'release').touch()
            for child in (a_writer, b_writer, c_writer):
                finished(child)
            assert a.choices()[0] == a.choices()[1] != prior[0]
            a.kill()
        peer.kill()  # No export flush supplies any acknowledged write.
        recovered = {name: b'' if args.arm == 'cut' else DATA[name] for name in ('a', 'b', 'c')}
        a.check_reopen(recovered)
        peer.check_reopen({'peer': DATA['peer']})
        print(json.dumps({'arm': args.arm, 'a': a_writer.pid, 'b': b_writer.pid, 'c': c_writer.pid,
                          'held_ns': held_ns, 'selected_before': prior[0].hex(),
                          'selected_after': a.choices()[0].hex(), 'exact_reopen': True}), flush=True)
    finally:
        for child in actors:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
        for pool in pools:
            pool.kill()
            if pool.log.exists():
                shutil.copyfile(pool.log, hold / f'{pool.point.parent.name}.log')
        if provider is not None and provider.poll() is None:
            provider.terminate()
            provider.wait(timeout=10)
        shutil.rmtree(root)


if __name__ == '__main__':
    if sys.argv[1:2] == ['actor']:
        actor(Path(sys.argv[2]), sys.argv[3], sys.argv[4])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
        parser.add_argument('provider', type=lambda path: Path(path).resolve(strict=True))
        parser.add_argument('arm', choices=('cut', 'release'))
        parser.add_argument('output', type=Path)
        run(parser.parse_args())
