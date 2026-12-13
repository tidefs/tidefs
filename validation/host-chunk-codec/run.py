#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Disposable FUSE comparison of the private one-message codec socket."""

import argparse
import concurrent.futures
import contextlib
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import statistics
import struct
import subprocess as sp
import tempfile
import threading
import time

GRAIN = 65536
RANDOM = hashlib.shake_256(b'host codec trial').digest(GRAIN)
DATA = RANDOM + (RANDOM[:GRAIN//8] + b'q' * (7*GRAIN//8)) * 3


def until(check, timeout=15):
    start = time.monotonic()
    while not check():
        assert time.monotonic() - start < timeout, 'timed out'
        time.sleep(.002)


class Pool:
    def __init__(self, base, cli, endpoint):
        base.mkdir()
        self.name = base.name
        self.cli = cli
        self.point = base / 'mnt'
        self.member = base / 'member'
        self.log = base / 'owner.log'
        self.point.mkdir()
        self.owner = None
        self.env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        self.env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(GRAIN))
        if endpoint:
            self.env['TIDEFS_HOST_CODEC_TRIAL'] = str(endpoint)
        with self.member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 512 << 20)
            os.fsync(f.fileno())

    def ctl(self, *args):
        return sp.run([self.cli, 'pool', *args], env=self.env, stdin=sp.DEVNULL,
                      stdout=sp.PIPE, check=True, timeout=30)

    def create(self):
        self.ctl('create', self.name, '--file-devices', '--no-mount', '--devices', self.member)
        self.ctl('set', self.name, 'compression.algorithm=zstd', '--devices', self.member)

    def mount(self, readonly=False):
        flags = ['--read-only'] if readonly else []
        with self.log.open('ab') as out:
            self.owner = sp.Popen([self.cli, 'pool', 'import', self.name, '--foreground', '--mountpoint',
                                   self.point, '-o', 'noatime', *flags, '--devices', self.member],
                                  env=self.env, stdin=sp.DEVNULL, stdout=out, stderr=out)
        try:
            until(self.point.is_mount)
        except BaseException:
            print(self.log.read_text()[-5000:], flush=True)
            raise

    def write(self, name, barrier=None, vary=False):
        p = self.point / name
        with p.open('xb', buffering=0) as f:
            if barrier:
                barrier.wait(timeout=5)
            start = time.monotonic_ns()
            payload = DATA if not vary else DATA[:GRAIN] + b'c'*GRAIN + DATA[2*GRAIN:]
            assert f.write(payload) == len(payload)
        closed = time.monotonic_ns()
        with p.open('rb', buffering=0) as f:
            os.fsync(f.fileno())
        return closed - start, time.monotonic_ns() - start

    def recover(self, paths, vary=False):
        self.cleanup()
        self.mount(readonly=True)
        for path in paths:
            payload = DATA if not vary else DATA[:GRAIN] + b'c'*GRAIN + DATA[2*GRAIN:]
            assert (self.point / path).read_bytes() == payload
        self.ctl('export', self.name)
        assert self.owner.wait(timeout=15) == 0 and not self.point.is_mount()
        self.owner = None

    def cleanup(self):
        if self.owner is not None and self.owner.poll() is None:
            self.owner.kill()
            assert self.owner.wait(timeout=10) == -9
        self.owner = None
        if self.point.is_mount():
            sp.run(['umount', '--lazy', '--no-canonicalize', self.point], check=True, timeout=10)


def fds(process):
    return len(list(Path(f'/proc/{process.pid}/fd').iterdir()))


def probe(provider, endpoint, pools, width):
    # Hold a single real accept worker. The peer sends no bytes until it is
    # closed, so it cannot produce a successful codec result.
    base = fds(provider)
    hold = socket.socket(socket.AF_UNIX)
    hold.connect(str(endpoint))
    until(lambda: fds(provider) == base + 1, .2)
    with concurrent.futures.ThreadPoolExecutor(1) as clients:
        peer = clients.submit(pools[1].write, 'width')
        try:
            if width == 1:
                time.sleep(.075)
                assert not peer.done(), 'peer bypassed the sole busy host worker'
            else:
                peer.result(timeout=.18)
                assert fds(provider) == base + 1, 'held slot must still be occupied'
        finally:
            hold.close()
        peer.result(timeout=3)


def different_input_proxy(listener, worker, ready, stop):
    listener.settimeout(.025)
    while not stop.is_set():
        try:
            request, _ = listener.accept()
        except TimeoutError:
            continue
        with request, request.makefile('rb') as incoming, socket.socket(socket.AF_UNIX) as upstream:
            request.settimeout(1)
            upstream.settimeout(1)
            upstream.connect(str(worker))
            header = incoming.read(18)
            assert len(header) == 18 and header[:4] == b'TFC1'
            size = int.from_bytes(header[-4:], 'little')
            source = incoming.read(size)
            assert len(source) == size and any(c != 0x7e for c in source)
            upstream.sendall(header + b'~' * size)
            with upstream.makefile('rb') as result:
                reply = result.read(6)
                algorithm, length = struct.unpack('<HI', reply)
                assert algorithm == 1 and 0 < length < size
                body = result.read(length)
                assert len(body) == length
            request.sendall(reply + body)
            ready.append(size)


def compare(base, args, mode, rounds):
    with contextlib.ExitStack() as cleanup:
        endpoint = None
        worker = None
        if mode in ('one', 'two', 'lost', 'wrong'):
            private = Path(tempfile.mkdtemp(prefix='hc.', dir='/run/tidefs'))
            cleanup.callback(private.rmdir)
            endpoint = private / 'write'
            width = 1 if mode == 'one' else 2
            worker = sp.Popen([args.provider, endpoint, str(width)], stdin=sp.DEVNULL)
            def stop():
                if worker.poll() is None:
                    worker.kill()
                    worker.wait(timeout=10)
                endpoint.unlink(missing_ok=True)
            cleanup.callback(stop)
            until(endpoint.is_socket)
        if mode == 'wrong':
            real = endpoint.with_name('real')
            endpoint.rename(real)
            cleanup.callback(real.unlink, missing_ok=True)
            listener = cleanup.enter_context(socket.socket(socket.AF_UNIX))
            listener.bind(str(endpoint))
            listener.listen(2)
            threads = cleanup.enter_context(concurrent.futures.ThreadPoolExecutor(1))
            wrong, stop = [], threading.Event()
            cleanup.callback(stop.set)
            proxy = threads.submit(different_input_proxy, listener, real, wrong, stop)
        cli = args.control if mode == 'stock' else args.candidate
        pools = [Pool(base / name, cli, endpoint) for name in ('qacodeca', 'qacodecb')]
        for p in pools:
            cleanup.callback(p.cleanup)
            p.create()
            p.mount()
        if mode in ('one', 'two'):
            probe(worker, endpoint, pools, width)
        if mode == 'wrong':
            for p in pools:
                p.write('wrong', vary=True)
                p.recover(['wrong'], vary=True)
            stop.set()
            proxy.result(timeout=3)
            assert wrong == [GRAIN] * 8, wrong
            print(json.dumps({'mode': mode, 'valid_wrong_replies': len(wrong), 'exact_reopen': True}), flush=True)
            return
        if mode == 'lost':
            worker.send_signal(signal.SIGSTOP)
            with concurrent.futures.ThreadPoolExecutor(2) as t:
                barrier = threading.Barrier(2)
                jobs = [t.submit(p.write, 'lost', barrier, vary=True) for p in pools]
                try:
                    def awaiting_reply(pool):
                        channels = Path(f'/proc/{pool.owner.pid}/task').glob('*/wchan')
                        return any(w.read_text().strip() == 'unix_stream_read_generic' for w in channels)
                    assert pools[0].owner.pid != pools[1].owner.pid
                    until(lambda: all(awaiting_reply(p) for p in pools), .2)
                    assert not any(job.done() for job in jobs)
                finally:
                    worker.kill()
                    assert worker.wait(timeout=10) == -9
                for job in jobs:
                    job.result(timeout=3)
            for p in pools:
                p.recover(['lost'], vary=True)
            print(json.dumps({'mode': mode, 'distinct_owners_waiting': len(pools), 'exact_reopen': True}), flush=True)
            return
        names = [f'f{i}' for i in range(rounds)]
        finishes = []
        started = time.monotonic_ns()
        with concurrent.futures.ThreadPoolExecutor(2) as clients:
            for name in names:
                barrier = threading.Barrier(2)
                jobs = [clients.submit(p.write, name, barrier) for p in pools]
                finishes.extend(j.result(timeout=10) for j in jobs)
        elapsed = (time.monotonic_ns() - started) / 1e9
        for i, p in enumerate(pools):
            p.recover(names + (['width'] if i == 1 and mode in ('one', 'two') else []))
        close, durable = zip(*finishes)
        def percentile(samples):
            return round(sorted(samples)[(len(samples)*95+99)//100-1] / 1e6, 3)
        print(json.dumps({'mode': mode, 'samples': len(close), 'mib_s': round(len(DATA)*len(close)/(1<<20)/elapsed, 3),
                          'close_p50_ms': round(statistics.median(close)/1e6,3), 'close_p95_ms': percentile(close),
                          'durable_p95_ms': percentile(durable), 'width_probe': width if mode in ('one','two') else None,
                          'exact_reopen': True}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('control','candidate','provider','scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('--modes', default='stock,local,one,two,lost,wrong')
    parser.add_argument('--rounds', type=int, default=24)
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    for mode in args.modes.split(','):
        assert mode in ('stock','local','one','two','lost','wrong')
        with tempfile.TemporaryDirectory(prefix='hc.', dir=args.scratch) as area:
            compare(Path(area), args, mode, args.rounds)
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
