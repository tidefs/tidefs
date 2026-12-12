#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Prove that separately mounted Pools share host read-worker capacity."""

import argparse
import hashlib
import os
from pathlib import Path
import runpy
import secrets
from select import select
import subprocess as sp
import sys
import tempfile


lifetime = Path(__file__).with_name('host-read-lifetime.py')
helpers = runpy.run_path(str(lifetime))
line, step, until = (helpers[key] for key in ('line', 'step', 'until'))
length = helpers['LENGTH']


def run(cli, worker, scratch, width):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_EXPERIMENT_CONTENT_UNITS='1', TIDEFS_CONTENT_CHUNK_SIZE=str(1 << 20),
               TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    names = (tuple(f'leaf-{i}' for i in range(max(width, 2))), ('peer',))
    files = {name: hashlib.shake_256(f'cross-pool:{name}'.encode()).digest(1 << 20)
             for group in names for name in group}
    pools = ['qacross' + secrets.token_hex(4) for _ in range(2)]
    processes = []

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=15, check=True)

    with tempfile.TemporaryDirectory(prefix='cross-', dir=scratch) as root:
        root = Path(root)
        members = [root / f'member-{i}' for i in range(2)]
        points = [root / f'mount-{i}' for i in range(2)]
        gate, lane = root / 'gate', root / 'lane'
        gate.mkdir(mode=0o700)
        lane.mkdir(mode=0o700)
        assert len(os.fsencode(lane / 'manifest-read')) < 108

        def start(args, config, log):
            with log.open('xb') as output:
                proc = sp.Popen(args, env=config, stdout=output, stderr=sp.STDOUT)
            processes.append(proc)
            return proc

        def mount(i, phase):
            config = env.copy()
            options = []
            if phase == 'active':
                config.update(TIDEFS_EXPERIMENT_HOST_FILE_READ=str(lane), TIDEFS_EXPERIMENT_HOST_READ_WIDTH=str(max(width, 2)),
                              TIDEFS_EXPERIMENT_HOST_REQUEST_VIEWS='published', TIDEFS_EXPERIMENT_HOST_MAP_UNITS='1',
                              TIDEFS_QA_UNIT_MAINTENANCE=str(root / 'unused-maintenance-gate'))
            elif phase == 'reopened':
                options.append('--read-only')
            proc = start([cli, 'pool', 'import', pools[i], '--foreground', '--mountpoint', points[i],
                          '-o', 'noatime', *options, '--devices', members[i]], config, root / f'{phase}-{i}.log')
            until(lambda: os.path.ismount(points[i]), proc)
            until(lambda: sp.run([cli, 'pool', 'status', pools[i]], env=env, stdout=sp.DEVNULL,
                                 stderr=sp.DEVNULL, timeout=2).returncode == 0, proc)
            return proc

        def unmount(i, proc):
            ctl('pool', 'export', pools[i])
            assert proc.wait(timeout=8) == 0 and not os.path.ismount(points[i])

        def actor(i, name):
            proc = sp.Popen([sys.executable, lifetime, 'read', points[i] / name, 'unit-two-workers'],
                            env=env, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
            processes.append(proc)
            line(proc, b'open')
            return proc

        def exact(proc, name):
            line(proc, f'data {length} {hashlib.sha256(files[name][:length]).hexdigest()}'.encode())
            assert proc.wait(timeout=2) == 0

        def events(log, prefix):
            return [row.split()[1:] for row in (root / log).read_text().splitlines() if row.startswith(prefix)]

        try:
            for i, group in enumerate(names):
                points[i].mkdir()
                with members[i].open('xb') as image:
                    image.truncate(128 << 20)
                ctl('pool', 'create', pools[i], '--file-devices', '--no-mount', '--devices', members[i])
                seeded = mount(i, 'seed')
                for name in group:
                    with (points[i] / name).open('xb', buffering=0) as writer:
                        assert writer.write(files[name]) == 1 << 20
                        os.fsync(writer.fileno())
                unmount(i, seeded)
            provider = start([worker, lane, str(width)], dict(env, TIDEFS_QA_CROSS_POOL_GATE=str(gate)), root / 'worker.log')
            until((lane / 'manifest-read').is_socket, provider)
            owners = [mount(i, 'active') for i in range(2)]
            assert len({provider.pid, *(owner.pid for owner in owners)}) == 3
            a = [actor(0, f'leaf-{i}') for i in range(width)]
            b = actor(1, 'peer')
            extra = actor(0, 'leaf-0') if width == 4 else None

            def held():
                return [(key, thread) for event, key, thread in events('worker.log', 'QA_CROSS ') if event == 'hold']

            for i, proc in enumerate(a, 1):
                step(proc, b'g')
                until(lambda: len(held()) == i, provider, timeout=.6)
            initial = held()
            assert len({key for key, _ in initial}) == width and len({thread for _, thread in initial}) == width
            assert all(key.startswith(f'{members[0].stat().st_ino}-') for key, _ in initial)
            assert all(thread.startswith(f'{provider.pid}/task/') for _, thread in initial)
            if extra:
                step(extra, b'g')
                line(extra, b'error EAGAIN', timeout=.5)
                assert extra.wait(timeout=1) == 0 and held() == initial
                print('local fifth read refused before worker admission', flush=True)
            step(b, b'g')
            until(lambda: any(row[0] == 'post' for row in events('active-1.log', 'QA_UNIT ')), b, timeout=.6)
            assert not select([p.stdout for p in (*a, b)], [], [], .08)[0]
            assert held() == initial, held()

            key, thread = initial[-1]
            (gate / key).touch(exist_ok=False)
            until(lambda: len(held()) == width + 1, provider, timeout=.6)
            bkey, bthread = held()[-1]
            assert bkey.startswith(f'{members[1].stat().st_ino}-') and bthread == thread
            assert not select([p.stdout for p in a[:-1]], [], [], 0)[0]
            (gate / bkey).touch(exist_ok=False)
            exact(b, 'peer')
            exact(a[-1], f'leaf-{width - 1}')
            for i in reversed(range(width - 1)):
                assert not select([p.stdout for p in a[:i+1]], [], [], 0)[0]
                (gate / initial[i][0]).touch(exist_ok=False)
                exact(a[i], f'leaf-{i}')
            if extra:
                retry = actor(0, 'leaf-0')
                step(retry, b'g')
                until(lambda: len(held()) == width + 2, provider, timeout=.6)
                assert held()[-1][0] == initial[0][0]
                exact(retry, 'leaf-0')
            history = events('worker.log', 'QA_CROSS ')
            assert sorted((k, t) for kind, k, t in history if kind == 'sealed') == sorted(held())
            for i in range(2):
                log = events(f'active-{i}.log', 'QA_UNIT ')
                posted = [row[1] for row in log if row[0] == 'post']
                replied = [row[1] for row in log if row[0] == 'reply' and row[2:] == ['current', str(length)]]
                assert len(posted) == (width + (extra is not None) if i == 0 else 1) and sorted(posted) == sorted(replied), log
                unmount(i, owners[i])
                reopened = mount(i, 'reopened')
                for name in names[i]:
                    assert (points[i] / name).read_bytes() == files[name]
                unmount(i, reopened)
            print(f'width={width}: owners {[owner.pid for owner in owners]}, worker {provider.pid}', flush=True)
            for row in history:
                print(' '.join(row), flush=True)
            print('other Pool reused the freed worker; exact live and reopened bytes', flush=True)
        except Exception:
            for log in sorted(root.glob('*.log')):
                print(f'{log.name}: {log.read_text()[-3000:]}', flush=True)
            raise
        finally:
            for proc in reversed(processes):
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)
            for point in points:
                if os.path.ismount(point):
                    sp.run(['umount', '--no-canonicalize', point], timeout=5, check=True)
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'worker', 'scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('width', type=int, choices=(1, 2, 4))
    args = parser.parse_args()
    run(args.cli, args.worker, args.scratch, args.width)
