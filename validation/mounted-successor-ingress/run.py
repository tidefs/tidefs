#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run three process cuts on the test-only FUSE successor carrier."""
import argparse
import contextlib
import os
from pathlib import Path
import signal
import subprocess as sp
import tempfile
import time

CUTS = ('held-verified', 'first-acked', 'both-acked')
REVERSE_CUTS = ('held-verified', 'first-only', 'first-acked', 'both-acked')


def wait_for(path, task):
    until = time.monotonic() + 8
    while not path.exists():
        assert task.poll() is None, (task.pid, task.returncode, path)
        assert time.monotonic() < until, path
        time.sleep(.005)


def command(binary, name):
    return [binary, name, '--ignored', '--nocapture', '--test-threads=1']


def kill(task):
    if task.poll() is None:
        task.kill()
        assert task.wait(timeout=10) == -signal.SIGKILL


class Owner:
    def __init__(self, base, socket, args, suffix, hold=None):
        self.args = args
        self.area = base / suffix
        self.area.mkdir()
        self.endpoint = socket.with_name(suffix)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        self.env.update(TIDEFS_TEST_RECLAIM_HOLD=str(self.area), TIDEFS_INGRESS_WORKER=str(socket),
                        TIDEFS_INGRESS_CLIENT=str(self.endpoint))
        if hold:
            self.env['TIDEFS_INGRESS_HOLD'] = str(hold)
        self.mountpoint = self.area / 'mount'
        self.log = base / f'{suffix}.log'
        with self.log.open('xb') as log:
            self.task = sp.Popen(command(args.binary, 'mounted_successor_cut_owner'),
                                 env=dict(self.env, LD_PRELOAD=str(args.shim)), stdout=log, stderr=log,
                                 stdin=sp.DEVNULL)

    def await_stage(self, stage):
        wait_for(self.area / stage, self.task)

    def touch(self, stage):
        (self.area / stage).touch(exist_ok=False)

    def cleanup(self):
        # A thread inside the killed owner may still have a kernel FUSE
        # request. Abort only this fixture's connection before reaping it.
        rows = [r.split() for r in Path('/proc/self/mountinfo').read_text().splitlines()]
        mount = next((r for r in rows if r[4] == str(self.mountpoint)), None)
        if self.task.poll() is None:
            self.task.kill()
        if mount:
            major, _, minor = mount[2].partition(':')
            assert major == '0' and mount[mount.index('-')+1].startswith('fuse'), mount
            abort = Path('/sys/fs/fuse/connections') / minor / 'abort'
            if abort.exists():
                try:
                    abort.write_text('1')
                except FileNotFoundError:
                    pass  # The connection closed after SIGKILL.
            sp.run(['umount','--lazy','--no-canonicalize',self.mountpoint],check=True,timeout=8)
        self.task.wait(timeout=10)
        self.endpoint.unlink(missing_ok=True)

    def cut(self, stage):
        self.await_stage(stage)
        assert self.task.poll() is None
        self.cleanup()
        assert self.task.returncode == -signal.SIGKILL
        env = dict(self.env, TIDEFS_INGRESS_CUT=stage)
        for writable in (False, True):
            if writable:
                env['TIDEFS_INGRESS_WRITABLE'] = '1'
            sp.run(command(self.args.binary, 'mounted_successor_cut_reopen'),
                   env=env, check=True, timeout=15)


def run_cut(args, stage):
    with tempfile.TemporaryDirectory(prefix='si.', dir=args.scratch) as area, \
         tempfile.TemporaryDirectory(prefix='si.', dir='/run/tidefs') as ipc, contextlib.ExitStack() as stack:
        area = Path(area)
        socket = Path(ipc) / 'worker'
        log = area / 'worker.log'
        hold = area / 'gate' if args.reverse else None
        worker_env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        worker_env['TIDEFS_INGRESS_WORKER'] = str(socket)
        if hold:
            hold.mkdir()
            worker_env['TIDEFS_INGRESS_HOLD'] = str(hold)
        with log.open('xb') as out:
            worker = sp.Popen(command(args.binary, 'mounted_successor_cut_worker'),
                              env=worker_env, stdout=out, stderr=out,
                              stdin=sp.DEVNULL)
        stack.callback(kill, worker)
        wait_for(socket, worker)
        a = Owner(area, socket, args, 'a', hold)
        stack.callback(a.cleanup)
        try:
            a.await_stage('held-verified')
            if hold:
                assert (hold / 'worker-held').exists() and not (a.area / 'prepared').exists()
                if stage != 'held-verified':
                    a.touch('release')
                    a.await_stage('first-only')
                    assert not (a.area / 'prepared').exists() and not (a.area / 'first-acked').exists()
                    print(f'{stage}: A fsync returned before B worker completion', flush=True)
                    if stage in ('first-acked', 'both-acked'):
                        (hold / 'release-worker').touch(exist_ok=False)
                        a.await_stage('first-acked')
                    if stage == 'both-acked':
                        a.touch('sync-later')
                a.cut(stage)
                if stage in ('first-acked', 'both-acked'):
                    assert f'prepared 65536 bytes for {a.endpoint}' in log.read_text()
                else:
                    assert 'prepared 65536 bytes' not in log.read_text()
                return
            if stage == 'held-verified':
                b = Owner(area, socket, args, 'peer')
                stack.callback(b.cleanup)
                b.await_stage('held-verified')
                b.touch('release')
                try:
                    b.await_stage('first-acked')
                except BaseException:
                    print('peer stages', sorted(p.name for p in b.area.iterdir()), flush=True)
                    sp.run(['ps', '-L', '-p', str(b.task.pid), '-o', 'pid,tid,stat,wchan:42,comm'], check=False, timeout=3)
                    raise
                b.touch('sync-later')
                b.cut('both-acked')
                assert not (a.area / 'release').exists() and a.task.poll() is None
                for o in (a, b):
                    assert f'prepared 65536 bytes for {o.endpoint}' in log.read_text()
                print(f'worker {worker.pid} completed requests for owners {a.task.pid}, {b.task.pid}; peer synced before release', flush=True)
            else:
                a.touch('release')
                a.await_stage('first-acked')
                if stage == 'both-acked':
                    a.touch('sync-later')
            a.cut(stage)
            assert f'prepared 65536 bytes for {a.endpoint}' in log.read_text()
        except BaseException:
            for path in sorted(area.glob('*.log')):
                print(path.name, path.read_text()[-6000:], flush=True)
            raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('binary', 'shim', 'scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('--cut', choices=REVERSE_CUTS)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    cuts = REVERSE_CUTS if args.reverse else CUTS
    assert args.cut is None or args.cut in cuts
    for stage in (args.cut,) if args.cut else cuts:
        assert not list(Path('/sys/fs/fuse/connections').iterdir())
        run_cut(args, stage)
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
