#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Prove that separately mounted Pools share host read-worker capacity."""

import argparse
import hashlib
import os
from pathlib import Path
import runpy
import secrets
import shutil
import signal
from select import select
import subprocess as sp
import sys
import tempfile


lifetime = Path(__file__).with_name('host-read-lifetime.py')
helpers = runpy.run_path(str(lifetime))
line, step, until = (helpers[key] for key in ('line', 'step', 'until'))
length = helpers['LENGTH']


def run(cli, worker, scratch, width, fault, reclaim, verifier, verify_case):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_EXPERIMENT_CONTENT_UNITS='1', TIDEFS_CONTENT_CHUNK_SIZE=str(1 << 20),
               TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    custody = fault in ('status', 'custody-death', 'copy-out')
    socket = 'manifest-read-custody' if custody else 'manifest-read'
    if custody:
        env['TIDEFS_EXPERIMENT_HOST_READ_CUSTODY'] = '1'
    names = (tuple(f'leaf-{i}' for i in range(max(width, 2))), ('peer',))
    files = {name: hashlib.shake_256(f'cross-pool:{name}'.encode()).digest(1 << 20)
             for group in names for name in group}
    pools = ['qacross' + secrets.token_hex(4) for _ in range(2)]
    processes = []

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=15, check=True)

    with (tempfile.TemporaryDirectory(prefix='cross-', dir=scratch) as root,
          tempfile.TemporaryDirectory(prefix='tide-verifier-', dir='/var/tmp') as service):
        root, service = Path(root), Path(service)
        verification = None
        verify_uid = 62045
        members = [root / f'member-{i}' for i in range(2)]
        points = [root / f'mount-{i}' for i in range(2)]
        gate, lane = root / 'gate', root / 'lane'
        maintenance, release_reclaim = root / 'maintenance', root / 'release-reclaim'
        gate.mkdir(mode=0o700)
        lane.mkdir(mode=0o700)
        assert len(os.fsencode(lane / socket)) < 108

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
                              TIDEFS_QA_UNIT_MAINTENANCE=str(maintenance))
                if fault:
                    config['TIDEFS_QA_CROSS_OWNER'] = '1'
                if reclaim and i == 0:
                    config.update(TIDEFS_EXPERIMENT_HOST_RECLAIM_JOIN='1',
                                  TIDEFS_QA_UNIT_RECLAIM_RELEASE=str(release_reclaim))
                if verification:
                    config.update(TIDEFS_EXPERIMENT_HOST_RECLAIM_JOIN='1',
                                  TIDEFS_EXPERIMENT_HOST_VERIFY_DIR=str(service / 'socket'),
                                  TIDEFS_EXPERIMENT_HOST_VERIFY_PID=str(verification.pid),
                                  TIDEFS_EXPERIMENT_HOST_VERIFY_UID=str(verify_uid))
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

        def actor(i, name, repeat=False):
            mode = 'unit-published-reclaim' if repeat else 'unit-two-workers'
            proc = sp.Popen([sys.executable, lifetime, 'read', points[i] / name, mode],
                            env=env, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
            processes.append(proc)
            line(proc, b'open')
            return proc

        def exact(proc, name, repeat=False):
            line(proc, f'data {length} {hashlib.sha256(files[name][:length]).hexdigest()}'.encode())
            if not repeat:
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
            worker_env = dict(env, TIDEFS_QA_CROSS_POOL_GATE=str(gate))
            if fault == 'copy-out':
                worker_env['TIDEFS_EXPERIMENT_HOST_READ_SPLICE_REUSE'] = '1'
            if fault == 'status':
                worker_env['TIDEFS_QA_LOSE_FIRST_READ_STATUS'] = '1'
            if fault == 'deadline':
                worker_env['TIDEFS_QA_CROSS_POOL_EXTENDED_HOLD'] = '1'
            provider = start([worker, lane, str(width)], worker_env, root / 'worker.log')
            until((lane / socket).is_socket, provider)
            if verifier:
                service.chmod(0o711)
                install = service / 'verifier'
                shutil.copyfile(verifier, install)
                install.chmod(0o755)
                endpoint = service / 'socket'
                endpoint.mkdir(mode=0o700)
                os.chown(endpoint, verify_uid, verify_uid)
                verification = start(['setpriv', f'--reuid={verify_uid}', f'--regid={verify_uid}',
                                      '--clear-groups', '--no-new-privs', install, endpoint, '4', '--verify'],
                                     env, root / 'verifier.log')
                until((endpoint / 'unit-verify').is_socket, verification)
                status = (Path('/proc') / str(verification.pid) / 'status').read_text()
                assert f'Uid:\t{verify_uid}\t{verify_uid}\t{verify_uid}\t{verify_uid}' in status
                assert 'CapEff:\t0000000000000000' in status
                verification.send_signal(signal.SIGSTOP)
                pid, stopped = os.waitpid(verification.pid, os.WUNTRACED)
                assert pid == verification.pid and os.WIFSTOPPED(stopped)
            owners = [mount(i, 'active') for i in range(2)]
            assert len({provider.pid, *(owner.pid for owner in owners)}) == 3
            if reclaim:
                obsolete = points[0] / 'obsolete'
                with obsolete.open('xb', buffering=0) as writer:
                    assert writer.write(b'x' * 4096) == 4096
                    os.fsync(writer.fileno())
                obsolete.unlink()
                directory = os.open(points[0], os.O_DIRECTORY | os.O_RDONLY)
                try:
                    os.fsync(directory)
                finally:
                    os.close(directory)
            a = [actor(0, name, repeat=reclaim) for name in names[0][:width]]
            b = actor(1, 'peer') if fault in ('status', 'copy-out') or not (fault or reclaim) else None
            extra = actor(0, 'leaf-0', repeat=reclaim) if width == 4 else None

            def held():
                return [(key, thread) for event, key, thread in events('worker.log', 'QA_CROSS ') if event == 'hold']

            for i, proc in enumerate(a, 1):
                step(proc, b'g')
                try:
                    until(lambda: len(held()) == i, provider, timeout=.6)
                except AssertionError:
                    if select([proc.stdout], [], [], 0)[0]:
                        print(f'unexpected actor output before worker hold: {proc.stdout.readline()!r}', flush=True)
                    raise
            initial = held()
            assert len({key for key, _ in initial}) == width and len({thread for _, thread in initial}) == width
            assert all(key.startswith(f'{members[0].stat().st_ino}-') for key, _ in initial)
            assert all(thread.startswith(f'{provider.pid}/task/') for _, thread in initial)
            def refuse_local():
                step(extra, b'g')
                line(extra, b'error EAGAIN', timeout=.5)
                assert extra.wait(timeout=1) == 0 and held() == initial

            def expect_error(proc):
                line(proc, b'error EIO')
                assert proc.wait(timeout=1) == 0

            worker_log = 'worker.log'
            if verification:
                step(b, b'g')
                (gate / initial[-1][0]).touch(exist_ok=False)
                until(lambda: len(held()) == width + 1, provider, timeout=.6)
                bkey, bthread = held()[-1]
                assert bkey.startswith(f'{members[1].stat().st_ino}-') and bthread == initial[-1][1]
                (gate / bkey).touch(exist_ok=False)
                for key, _ in initial[:-1]:
                    (gate / key).touch(exist_ok=False)
                until(lambda: len([row for row in events(worker_log, 'QA_CROSS ') if row[0] == 'sealed'])
                      == width + 1, provider, timeout=.6)
                assert not select([p.stdout for p in (*a, b)], [], [], .08)[0]
                before = held()
                step(extra, b'g')
                line(extra, b'error EAGAIN', timeout=.5)
                assert extra.wait(timeout=1) == 0 and held() == before
                if verify_case == 'loss':
                    verification.kill()
                    assert verification.wait(timeout=2) == -signal.SIGKILL
                    for proc in (*a, b):
                        expect_error(proc)
                    retry = actor(0, 'leaf-0')
                    step(retry, b'g')
                    expect_error(retry)
                    assert len(held()) == width + 2
                    print('verifier loss failed five replies and retry without an inline fallback', flush=True)
                else:
                    verification.send_signal(signal.SIGCONT)
                    exact(b, 'peer')
                    for proc, name in zip(a, names[0]):
                        exact(proc, name)
                    print('stopped verifier did not hold read workers; resumed verifier returned five exact reads', flush=True)
            elif reclaim:
                def owner_events():
                    return events('active-0.log', 'QA_UNIT ')

                posts = [row[1:] for row in owner_events() if row[0] == 'post']
                assert len(posts) == width
                maintenance.touch(exist_ok=False)
                until(lambda: {row[2] for row in owner_events() if row[:2] == ['join', 'reclaim']}
                      == {row[1] for row in posts}, owners[0], timeout=1.3)
                maintenance.unlink()
                for key, _ in reversed(initial):
                    (gate / key).touch(exist_ok=False)
                until(lambda: {row[1] for row in owner_events() if row[0] == 'parked'}
                      == {row[0] for row in posts}, owners[0], timeout=.6)
                assert not select([p.stdout for p in a], [], [], 0)[0]
                # Unlike saturation before reclaim, all worker transfers have
                # now finished. Read slots must still be held by the join.
                step(extra, b'g')
                line(extra, b'error EAGAIN', timeout=.5)
                assert held() == initial
                assert not select([p.stdout for p in a], [], [], 0)[0]
                release_reclaim.touch(exist_ok=False)
                step(extra, b'x')
                assert extra.wait(timeout=1) == 0
                for proc, name in zip(a, names[0]):
                    exact(proc, name, repeat=True)
                history = owner_events()
                settled, = [j for j, row in enumerate(history)
                            if row[:2] == ['reclaim', 'settled'] and int(row[2]) > 0]
                assert history[settled][3] == '0', history
                for identifier, _, _ in posts:
                    parked = next(j for j, row in enumerate(history) if row == ['parked', identifier, str(length)])
                    reply, = [j for j, row in enumerate(history) if row == ['reply', identifier, 'current', str(length)]]
                    assert parked < settled < reply, history
                for j, (proc, name) in enumerate(zip(a, names[0]), 1):
                    step(proc, b'g')
                    until(lambda: len(held()) == width + j, provider, timeout=.6)
                    assert held()[-1][0] == initial[j - 1][0]
                    exact(proc, name, repeat=True)
                    step(proc, b'x')
                    assert proc.wait(timeout=1) == 0
                again = [row[2:] for row in owner_events() if row[0] == 'post'][width:]
                assert again == [row[1:] for row in posts]
                for row in dict.fromkeys(tuple(row) for row in owner_events()):
                    print('QA_UNIT', ' '.join(row), flush=True)
                print('reclaim: all four replies parked, fifth refused, same handles and frames reused', flush=True)
            elif fault == 'deadline':
                for proc in a:
                    expect_error(proc)
                refuse_local()
                assert not events('active-0.log', 'QA_CROSS ')
                assert not [row for row in events(worker_log, 'QA_CROSS ') if row[0] == 'sealed']
                print('four expired replies, fifth local read refused, no transfer retired', flush=True)
                (gate / initial[-1][0]).touch(exist_ok=False)
                until(lambda: len(events('active-0.log', 'QA_CROSS ')) == 1, owners[0], timeout=.6)
                retry = actor(0, f'leaf-{width - 1}')
                step(retry, b'g')
                exact(retry, f'leaf-{width - 1}')
                assert len(events('active-0.log', 'QA_CROSS ')) == 1
                assert [(k, t) for kind, k, t in events(worker_log, 'QA_CROSS ') if kind == 'hold'][-1][0] == initial[-1][0]
                for key, _ in initial[:-1]:
                    (gate / key).touch(exist_ok=False)
                until(lambda: len(events('active-0.log', 'QA_CROSS ')) == width, owners[0], timeout=.6)
                assert sorted((k, t) for kind, k, t in events(worker_log, 'QA_CROSS ') if kind == 'sealed') == sorted(held())
                print('one retirement admitted a fresh exact read while three old transfers remained held', flush=True)
            elif fault == 'status':
                expect_error(a[0])
                assert events(worker_log, 'QA_CUSTODY ') == [['status-lost']]
                refuse_local()
                step(b, b'g')
                until(lambda: events('active-1.log', 'QA_UNIT '), b, timeout=1)
                assert not select([p.stdout for p in (*a[1:], b)], [], [], .08)[0]
                assert held() == initial
                assert not events('active-0.log', 'QA_CROSS ')
                first, thread = initial[0]
                (gate / first).touch(exist_ok=False)
                until(lambda: len(events('active-0.log', 'QA_CROSS ')) == 1, owners[0], timeout=1)
                until(lambda: len(held()) == width + 1, provider, timeout=1)
                key, actual_thread = held()[-1]
                assert key.startswith(f'{members[1].stat().st_ino}-') and actual_thread == thread
                (gate / key).touch(exist_ok=False)
                exact(b, 'peer')
                retry = actor(0, 'leaf-0')
                step(retry, b'g')
                exact(retry, 'leaf-0')
                assert held()[-1] == (first, thread)
                assert not select([p.stdout for p in a[1:]], [], [], 0)[0]
                for i, (key, _) in enumerate(initial[1:], 1):
                    (gate / key).touch(exist_ok=False)
                    exact(a[i], f'leaf-{i}')
                print('status EOF refused reuse until the worker released custody; both Pools then read exact bytes', flush=True)
            elif fault == 'copy-out':
                refuse_local()
                first, thread = initial[0]
                (gate / 'reject-output').touch(exist_ok=False)
                (gate / first).touch(exist_ok=False)
                expect_error(a[0])
                assert ['discarded', first, thread] in events(worker_log, 'QA_CROSS ')
                step(b, b'g')
                until(lambda: len(held()) == width + 1, provider, timeout=1)
                key, actual_thread = held()[-1]
                assert key.startswith(f'{members[1].stat().st_ino}-') and actual_thread == thread
                (gate / key).touch(exist_ok=False)
                exact(b, 'peer')
                retry = actor(0, 'leaf-0')
                step(retry, b'g')
                exact(retry, 'leaf-0')
                assert held()[-1] == (first, thread)
                assert not select([p.stdout for p in a[1:]], [], [], 0)[0]
                for i, (key, _) in enumerate(initial[1:], 1):
                    (gate / key).touch(exist_ok=False)
                    exact(a[i], f'leaf-{i}')
                print('rejected output discarded the copy pipe; the same worker then served both Pools exactly', flush=True)
            elif fault in ('loss', 'custody-death'):
                provider.kill()
                assert provider.wait(timeout=2) == -signal.SIGKILL
                for proc in a:
                    expect_error(proc)
                assert not [row for row in events(worker_log, 'QA_CROSS ') if row[0] == 'sealed']
                assert not events('active-0.log', 'QA_CROSS ')
                (lane / socket).unlink()
                for key, _ in initial:
                    (gate / key).touch(exist_ok=False)
                restarted = start([worker, lane, str(width)], worker_env, root / 'restart.log')
                until((lane / socket).is_socket, restarted)
                if custody:
                    assert extra is not None
                    step(extra, b'g')
                    exact(extra, 'leaf-0')
                    assert len(events('restart.log', 'QA_CROSS ')) == 2
                    print('worker death failed four replies; the independent pipe released capacity for exact reuse', flush=True)
                else:
                    refuse_local()
                    assert not events('restart.log', 'QA_CROSS ')
                    print('worker loss failed four replies; replacement worker did not reopen old raw pin capacity', flush=True)
            else:
                if extra:
                    refuse_local()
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
                assert sorted((k, t) for kind, k, t in events(worker_log, 'QA_CROSS ') if kind == 'sealed') == sorted(held())
            history = events(worker_log, 'QA_CROSS ')
            for i in range(2):
                log = events(f'active-{i}.log', 'QA_UNIT ')
                posted = [row[1] for row in log if row[0] == 'post']
                replied = [row[1] for row in log if row[0] == 'reply' and row[2:] == ['current', str(length)]]
                if verification:
                    # The verifier CLI is clean; routing is checked from
                    # gated worker offsets, not owner diagnostic markers.
                    assert not posted and not replied
                    assert len(held()) == width + 1 + (verify_case == 'loss')
                elif reclaim:
                    assert len(posted) == (width * 2 if i == 0 else 0) and sorted(posted) == sorted(replied), log
                elif custody:
                    assert len(posted) == ((width + 1) if i == 0 else int(fault in ('status', 'copy-out'))), log
                elif fault:
                    want = width + (fault == 'deadline') if i == 0 else 0
                    assert len(posted) == want and replied == (posted[width:] if i == 0 else []), log
                else:
                    assert len(posted) == (width + (extra is not None) if i == 0 else 1) and sorted(posted) == sorted(replied), log
                unmount(i, owners[i])
                reopened = mount(i, 'reopened')
                for name in names[i]:
                    assert (points[i] / name).read_bytes() == files[name]
                unmount(i, reopened)
            print(f'width={width}: owners {[owner.pid for owner in owners]}, worker {provider.pid}', flush=True)
            for row in history:
                print(' '.join(row), flush=True)
            if verification:
                print(f'verifier {verify_case}: exact bytes after read-only reopen', flush=True)
            elif reclaim:
                print('reclaim: exact bytes after read-only reopen', flush=True)
            elif fault:
                print(f'{fault}: exact bytes after read-only reopen', flush=True)
            else:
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
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--fault', choices=('deadline', 'loss', 'status', 'custody-death', 'copy-out'))
    mode.add_argument('--reclaim', action='store_true')
    parser.add_argument('--verifier', type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('--verify-case', choices=('progress', 'loss'))
    args = parser.parse_args()
    if bool(args.verifier) != bool(args.verify_case) or (args.verifier and (args.fault or args.reclaim or args.width != 4)):
        parser.error('verifier trial requires a verifier, a case and width four')
    if (args.fault or args.reclaim) and args.width != 4:
        parser.error('failure and reclaim trials require four worker slots')
    run(args.cli, args.worker, args.scratch, args.width, args.fault, args.reclaim, args.verifier, args.verify_case)
