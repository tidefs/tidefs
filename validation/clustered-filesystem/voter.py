#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise installed three-voter admission and cold restart on real members."""
import argparse
from contextlib import ExitStack
import errno
import fcntl
import json
import os
from pathlib import Path
from queue import Empty, Queue
import runpy
import socket
import subprocess as sp
import time
from threading import Event

from machine import root_generation, root_slots
from reply_cut import ObservationStreams, relays
from seed import DATA, FS, POOL, Lab, durable, fingerprint, require

SLOTS = (1, 2, 3)
ADDRS = [f'127.0.0.1:{port}' for port in (17651, 17652, 17653)]


def wait_for(test, reason, seconds=12):
    until = time.monotonic() + seconds
    while not test():
        require(time.monotonic() < until, reason)
        time.sleep(.05)


# Thirteen guards leave room for the renamed payload inode in one Names leaf.
CAPACITY_GUARDS = [f'g{i:02d}-' + 'x' * 246 for i in range(13)]


def check_directory_capacity(mount, mode, slot_is_free):
    """Retain different exact listings without approaching the handle count."""
    snapshots = []
    twin = None
    current = 'source'
    flags = os.O_RDONLY | os.O_DIRECTORY
    max_captures = 40

    def entries(fd):
        os.lseek(fd, 0, os.SEEK_SET)
        with os.scandir(fd) as listing:
            return [(entry.name, entry.inode()) for entry in listing]

    def expected(name):
        return sorted([*guards, (name, inode)])

    def open_directory():
        return os.open(mount, flags)

    def assert_full():
        try:
            fd = open_directory()
        except OSError as exc:
            require(exc.errno == errno.ENOMEM, f'expected byte refusal, got {exc}')
        else:
            os.close(fd)
            raise RuntimeError('new directory capture exceeded the cell')

    with (mount / current).open('rb', buffering=0) as source:
        inode = os.fstat(source.fileno()).st_ino
        guards = [(name, (mount / name).stat().st_ino) for name in CAPACITY_GUARDS]
        require(len({i for _, i in guards} | {inode}) == 14, 'seed did not have distinct inodes')
        try:
            for i in range(max_captures):
                name = f'v{i:02d}-' + 'y' * 246
                os.rename(mount / current, mount / name)
                current = name
                try:
                    fd = open_directory()
                except OSError as exc:
                    require(mode == 'configured' and exc.errno == errno.ENOMEM,
                            f'capture {i + 1} returned {exc}')
                    break
                snapshots.append((fd, expected(name)))
                if i == 0:
                    twin = open_directory()
                    require(entries(twin) == expected(name), 'equal capture changed rows')
            count = len(snapshots)
            require(os.pread(source.fileno(), len(DATA), 0) == DATA,
                    'directory pressure changed the direct file bytes')
            require((mount / current).stat().st_ino == inode, 'rename changed the data inode')
            if mode == 'configured':
                require(1 < count < max_captures and not slot_is_free(),
                        'fixture did not exhaust a held cell below the handle limit')
                original, first = snapshots.pop(0)
                require(entries(original) == first and entries(twin) == first,
                        'pressure changed the first shared capture')
                os.close(original)
                assert_full()
                for fd, rows in snapshots:
                    require(entries(fd) == rows, 'refusal changed an existing capture')
                os.close(twin)
                twin = None

                def reopen_after_release():
                    try:
                        fd = open_directory()
                    except OSError as exc:
                        require(exc.errno == errno.ENOMEM, f'expected release, got {exc}')
                        return False
                    snapshots.append((fd, expected(current)))
                    return True

                wait_for(reopen_after_release, 'last share did not return capture bytes')
                require(not slot_is_free(), 'byte release incorrectly released a live cell')
                print(f'configured cell admitted {count} distinct captures; capture {count + 1} '
                      'refused until the last equal handle closed', flush=True)
            else:
                require(count == max_captures, 'unconfigured control stopped early')
                print(f'no-policy control admitted all {count} distinct captures', flush=True)
            for fd, rows in snapshots:
                require(entries(fd) == rows, 'capture changed after credit reuse')
            os.rename(mount / current, mount / 'source')
            require(os.pread(source.fileno(), len(DATA), 0) == DATA,
                    'rewinding the namespace changed the original file')
        finally:
            if twin is not None:
                os.close(twin)
            for fd, _ in snapshots:
                os.close(fd)
    if mode == 'configured':
        wait_for(slot_is_free, 'draining distinct captures kept the host cell')
    require(os.listdir(mount) == sorted([*CAPACITY_GUARDS, 'source']), 'cold capture rows differ')


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
    p.add_argument('work', type=lambda path: Path(path).resolve())
    p.add_argument('--virtiofs-recall', action='store_true', help='recall a live guest for a waiting FUSE writer')
    p.add_argument('--virtiofs-retry', action='store_true', help='resolve a lost edit reply with guest fsync')
    p.add_argument('--virtiofs-lost-reply', action='store_true', help='lose an edit reply, reset the guest and verify custody')
    p.add_argument('--virtiofs', action='store_true', help='attach a real ARM64 guest and hand back to host FUSE')
    for name in ('guest-kernel', 'guest-busybox', 'guest-module'):
        p.add_argument('--' + name, type=lambda path: Path(path).resolve(strict=True))
    p.add_argument('--interrupt-waiter', action='store_true',
                   help='stop a queued FUSE holder and require exact withdrawal')
    p.add_argument('--mount-refused', action='store_true',
                   help='require release of an unused grant after the kernel refuses FUSE setup')
    p.add_argument("--mounted", action="store_true", help="exercise real quorum FUSE I/O and clean handback")
    p.add_argument('--reply-cut', choices=('retry', 'abandon'),
                   help='drop encrypted mutation replies; retry exactly or refuse unmount return')
    p.add_argument('--observe-stream', action='store_true',
                   help='test bounded observation TLS reuse and force a warm stream closed')
    edit = p.add_mutually_exclusive_group()
    edit.add_argument('--overwrite', action='store_true', help='overwrite an existing range instead of renaming')
    edit.add_argument('--resize', action='store_true', help='extend a file with ftruncate instead of renaming')
    p.add_argument('--rename-preflight', action='store_true', help='check alias and occupied target before a rename')
    p.add_argument('--shared-directories', action='store_true', help='hold equal directory captures at the handle limit')
    p.add_argument('--directory-host-ram', action='store_true',
                   help='exercise directory capture contention with an ordinary FUSE Pool')
    p.add_argument('--directory-capacity', choices=('configured', 'no-policy'),
                   help='measure how many distinct directory captures a reserved cell admits')
    p.add_argument('--directory-timing', choices=('configured', 'no-policy'))
    p.add_argument('--directory-probe', type=lambda path: Path(path).resolve(strict=True))
    p.add_argument('--measure-overwrite', type=int, choices=(24, 96),
                   help='measure durable overwrites of one range, then verify cold handback')
    p.add_argument('--exhaust-overwrite', action='store_true', help='fill the append carrier through Linux pwrite')
    p.add_argument('--exhaust-reply-cut', action='store_true', help='also lose the first capacity refusal reply')
    p.add_argument('--reclaim-follower', action='store_true',
                   help='run overwrite, cold catch-up and failover on a smaller reclaimable voter')
    args = p.parse_args()
    if sum((args.virtiofs, args.virtiofs_lost_reply, args.virtiofs_recall, args.virtiofs_retry)) > 1:
        p.error('select one virtiofs scenario')
    args.virtiofs |= args.virtiofs_lost_reply or args.virtiofs_recall or args.virtiofs_retry
    if args.virtiofs and (args.mounted or args.reply_cut or args.observe_stream or args.overwrite
                          or args.resize or args.rename_preflight or args.measure_overwrite
                          or args.exhaust_overwrite or args.exhaust_reply_cut or args.reclaim_follower
                          or not args.guest_kernel or not args.guest_busybox):
        p.error('--virtiofs requires its own scenario with --guest-kernel and --guest-busybox')
    if args.reclaim_follower and (not args.mounted or args.exhaust_overwrite or args.overwrite or args.resize
                                  or args.rename_preflight or args.reply_cut or args.observe_stream
                                  or args.measure_overwrite):
        p.error('--reclaim-follower needs its own --mounted scenario')
    if args.exhaust_reply_cut and not args.exhaust_overwrite:
        p.error('--exhaust-reply-cut requires --exhaust-overwrite')
    if args.exhaust_overwrite and (not args.mounted or args.overwrite or args.resize or args.rename_preflight
                                   or args.reply_cut or args.observe_stream or args.measure_overwrite):
        p.error('--exhaust-overwrite needs its own --mounted scenario')
    if args.measure_overwrite and (not args.mounted or args.overwrite or args.resize or args.rename_preflight
                                   or args.reply_cut or args.observe_stream):
        p.error('--measure-overwrite needs its own --mounted scenario')
    if (args.overwrite or args.resize) and not args.mounted:
        p.error('--overwrite and --resize require --mounted')
    if args.rename_preflight and (not args.mounted or args.overwrite or args.resize):
        p.error('--rename-preflight requires a mounted rename workload')
    if args.shared_directories and (not args.mounted or any((args.overwrite, args.resize,
            args.exhaust_overwrite, args.measure_overwrite, args.reclaim_follower, args.reply_cut))):
        p.error('--shared-directories requires an ordinary mounted rename workload')
    if args.directory_host_ram and not args.shared_directories:
        p.error('--directory-host-ram requires --shared-directories')
    if bool(args.directory_timing) != bool(args.directory_probe):
        p.error('--directory-timing requires --directory-probe and vice versa')
    if (args.directory_capacity or args.directory_timing) and (not args.mounted or any((args.directory_host_ram,
            args.shared_directories, args.rename_preflight, args.overwrite, args.resize,
            args.reclaim_follower, args.exhaust_overwrite, args.measure_overwrite,
            args.interrupt_waiter, args.mount_refused, args.reply_cut, args.observe_stream))):
        p.error('directory capacity and timing each require a mounted rename workload')
    if args.directory_capacity and args.directory_timing:
        p.error('run directory capacity and timing separately')
    if (args.reply_cut or args.observe_stream) and not args.mounted:
        p.error('--reply-cut and --observe-stream require --mounted')
    require(os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net'),
            'run only in an isolated network namespace')
    sp.run(['ip', 'link', 'set', 'lo', 'up'], check=True, timeout=5)
    os.umask(0o077)
    args.work.mkdir()
    lab = Lab(args.cli, args.work)
    certs = args.work / 'certs'
    certs.mkdir()
    fixtures = Path(__file__).resolve().parents[1] / 'clustered-ublk-cut' / 'run.py'
    helpers = runpy.run_path(str(fixtures))
    helpers['certificates'](certs)

    def journal(i):
        return args.work / f'journal-{i}'

    def certificate(name):
        return certs / name

    def enroll(i, slot):
        if args.exhaust_overwrite:
            _, common = lab.member(i)
            lab.run('pool', 'create', POOL, *common, '--file-devices', '--member-bytes', str((2 << 20) + (64 << 12)))
            lab.run('filesystem', 'create', f'{POOL}/{FS}', *common)
        elif args.reclaim_follower and i == 2:
            _, common = lab.member(i)
            lab.run('pool', 'create', POOL, *common, '--file-devices', '--reclaimable',
                    '--member-bytes', str((2 << 20) + (64 << 12)))
            lab.run('filesystem', 'create', f'{POOL}/{FS}', *common)
        else:
            lab.init(i)
        with lab.mounted(i) as mount:
            durable(mount / 'source', DATA)
            if args.directory_capacity or args.directory_timing:
                for name in CAPACITY_GUARDS:
                    durable(mount / name, b'')
            if args.rename_preflight:
                os.link(mount / 'source', mount / 'alias')
                durable(mount / 'occupied', b'independent inode')
        root = lab.seed(i)
        member, common = lab.member(i)
        lab.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}', *common,
                '--root', root, '--slot', str(slot), '--state-dir', journal(i), '--create')
        return root, (member, fingerprint(member))

    seeded = {i: enroll(i, i if i in SLOTS else 1) for i in (*SLOTS, 4)}
    root = seeded[1][0]
    require(all(seed == root for seed, _ in seeded.values()), 'not an identical seed')

    def command(slot, *, which=None, bootstrap=False, control=False, holders=False):
        which = slot if which is None else which
        member, _ = lab.member(slot)
        cmd = ['cluster', 'voter', '--pool-id', POOL, '--dataset-id', FS,
               '--root', root, '--slot', str(slot), '--state-dir', journal(which),
               '--ca', certificate('ca.der'), '--private-key', certificate(f'v{slot}.key'),
               '--peer-address', *ADDRS, '--peer-name', 'v1', 'v2', 'v3',
               '--peer-incarnation', '1', '1', '1', '--peer-certificate',
               *[certificate(f'v{i}.der') for i in SLOTS]]
        if control:
            return [*cmd, '--control-only']
        cmd.extend(['--filesystem-member', member, '--filesystem-member-id', f'{slot:02x}' * 16])
        if holders:
            cmd.extend(['--holder-service-address', f'127.0.0.1:{17660 + slot}',
                        '--holder-service-incarnation', '1',
                        '--holder-service-certificate', certificate(f's{slot}.der'),
                        '--holder-service-key', certificate(f's{slot}.key'),
                        '--writer-id', 'aa' * 16, 'bb' * 16, '--writer-incarnation', '1', '1',
                        '--writer-certificate', certificate('w1.der'), certificate('w2.der')])
            if args.interrupt_waiter:
                for flag, value in (('--writer-id', 'cc' * 16),
                                    ('--writer-incarnation', '1'),
                                    ('--writer-certificate', certificate('w3.der'))):
                    cmd.insert(cmd.index(flag) + 3, value)
        return [*cmd, '--bootstrap-filesystem'] if bootstrap else cmd

    def refusal(slot, text, **kwargs):
        r = lab.run(*command(slot, **kwargs), check=False)
        message = r.stderr.decode(errors='replace')
        require(r.returncode == 1 and text in message and 'listening on' not in message
                and 'confirmed a fresh majority' not in message,
                f'expected {text}: {r.returncode} {r.stdout!r} {message}')

    def boundary(i):
        return json.loads((journal(i) / 'image').read_bytes()[40:])

    with socket.socket() as blocked:
        blocked.bind(('127.0.0.1', 17661))
        blocked.listen()
        refusal(1, 'No such file', which=5, holders=True)
    refusal(1, 'FilesystemBindingMismatch', which=4)
    refusal(1, 'invalid pool log or voter identity', control=True)
    refusal(2, 'pristine enrolled slot 1', bootstrap=True)
    require(not journal(5).exists() and all(boundary(i)['end'] == 0 for i in SLOTS),
            'a rejected start changed an enrolled journal')

    running = {}

    def start(attempt, slot, **kwargs):
        log = args.work / f'{attempt}-{slot}.log'
        with log.open('wb') as out:
            proc = sp.Popen([args.cli, *command(slot, holders=True, **kwargs)], stdout=out, stderr=out)
        running[slot] = (proc, log)

    def reported(slot, text):
        proc, log = running[slot]
        message = log.read_text(errors='replace')
        require(proc.poll() is None, f'voter {slot} exited: {message}')
        return text in message

    def stop():
        for proc, _ in running.values():
            if proc.poll() is None:
                proc.kill()
        for proc, _ in running.values():
            proc.wait(timeout=5)
        running.clear()

    def ready(earlier, slots=SLOTS):
        return all(reported(i, 'holder service on') for i in slots) and any(
            reported(i, 'confirmed a fresh majority') for i in slots) and all(
            (record := boundary(i))['committed'] is not None
            and record['committed']['leader_id'] > earlier for i in slots)

    try:
        start('initial', 2)
        start('initial', 3)
        start('initial', 1, bootstrap=True)
        wait_for(lambda: ready(0), 'initial three-voter majority or durable commitment missing')
        term = max(boundary(i)['committed']['leader_id'] for i in SLOTS)
        old = next(i for i in SLOTS if reported(i, 'confirmed a fresh majority'))
        print(f'initial filesystem quorum durably committed term {term}', flush=True)
        stop()
        refusal(1, 'pristine enrolled slot 1', bootstrap=True)
        start('alone', old)
        wait_for(lambda: reported(old, 'listening on'), 'old leader did not cold-open')
        time.sleep(1)
        require(not reported(old, 'confirmed a fresh majority'), 'one voter reported majority')
        stop()
        peers = tuple(i for i in SLOTS if i != old)
        for i in peers:
            start('cold', i)
        wait_for(lambda: ready(term, peers), 'surviving pair did not elect a new leader')
        start('cold', old)
        wait_for(lambda: ready(term), 'all three journals did not catch up to the new term')
        print('all three original journals recovered; a new term reached majority', flush=True)
    finally:
        stop()
    for _, (member, checksum) in seeded.values():
        require(fingerprint(member) == checksum, 'control-plane start changed filesystem member')
    print('wrong/missing journal, wrong mode, and repeated bootstrap refused; members unchanged')

    if not (args.mounted or args.virtiofs or args.mount_refused or args.interrupt_waiter):
        return

    cutting = Event()
    dropped = Queue()
    streams = ObservationStreams() if args.observe_stream else None
    port = 17670 if args.reply_cut or args.exhaust_reply_cut or args.virtiofs_lost_reply or args.virtiofs_retry or streams is not None else 17660
    def fail_with(err, action, failure):
        try:
            action()
        except OSError as exc:
            require(exc.errno == err, f'{failure}: {exc}')
        else:
            raise RuntimeError(failure)

    def holder_options(number):
        state = args.work / f'holder-{number}'
        state.mkdir(mode=0o700, exist_ok=True)
        return ['--pool-id', POOL,
                        '--dataset-id', FS, '--root', root, '--holder-id', ('aa', 'bb', 'cc')[number - 1] * 16,
                        '--holder-incarnation', '1', '--state-dir', state, '--ca', certificate('ca.der'),
                        '--holder-certificate', certificate(f'w{number}.der'), '--holder-key', certificate(f'w{number}.key'),
                        '--service-address', *[f'127.0.0.1:{port + slot}' for slot in SLOTS],
                        '--service-name', 's1', 's2', 's3', '--service-incarnation', '1', '1', '1',
                        '--service-certificate', *[certificate(f's{slot}.der') for slot in SLOTS]]

    def mount_cmd(number):
        target = args.work / f'cluster-mount-{number}'
        target.mkdir(exist_ok=True)
        return target, ['cluster', 'filesystem-mount', target, *holder_options(number)]

    def start_mount(number, *additional):
        target, argv = mount_cmd(number)
        argv.extend(additional)
        log = args.work / f'holder-{number}.log'
        with log.open('wb') as out:
            proc = sp.Popen([args.cli, *argv], stdout=out, stderr=out)
        def ready_mount():
            require(proc.poll() is None, f'mount exited: {log.read_text()}')
            return target.is_mount()
        try:
            wait_for(ready_mount, f'cluster mount did not start: {log}', seconds=22)
        except BaseException:
            proc.kill()
            proc.wait()
            raise
        return target, proc, log

    mounted = []
    stack = ExitStack()
    directory = ExitStack()
    extra_directories = []
    try:
        if args.directory_host_ram or args.directory_capacity or args.directory_timing:
            ram = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission' / 'run.py'))
            runtime_mount = sp.check_output(['findmnt', '-rnf', '-T', '/run', '-o', 'TARGET,FSTYPE,PROPAGATION'],
                                            text=True, timeout=5).split()
            require(os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
                    and runtime_mount == ['/run', 'tmpfs', 'private'] and not any(Path('/run').iterdir()),
                    'directory RAM fixture requires a fresh private tmpfs at /run')
            ram['RUNTIME'].mkdir(mode=0o755)
            ram['require_private_runtime']()
            if args.directory_host_ram or 'configured' in (args.directory_capacity, args.directory_timing):
                slot = ram['configure']('one') / 'slot-0'
            if args.directory_host_ram:
                neighbor = ram['Pool'](args.cli, args.work / 'local-neighbor', b'R')
                stack.callback(neighbor.close)
                neighbor.seed()
        if args.reply_cut or args.exhaust_reply_cut or args.virtiofs_lost_reply or args.virtiofs_retry or streams is not None:
            stack.enter_context(relays(SLOTS, helpers['offers_alpn'], cutting, dropped, streams))
        floor = max(boundary(i)['committed']['index'] for i in SLOTS)
        if args.reclaim_follower:
            for i in (1, 3):
                start('mounted', i)
            wait_for(lambda: ready(0, (1, 3)), 'large pair failed to elect leader')
            start('mounted', 2)
        else:
            for i in SLOTS:
                start('mounted', i)
        wait_for(lambda: ready(0) and all(boundary(i)['committed']['index'] >= floor for i in SLOTS), 'no voter majority for mounted workload')
        if args.interrupt_waiter:
            first = start_mount(1)
            mounted.append(first)
            before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
            target, argv = mount_cmd(2)
            log = args.work / 'holder-2.log'
            with log.open('wb') as out:
                waiting = sp.Popen([args.cli, *argv, '--handoff-timeout', '60'], stdout=out, stderr=out)
            mounted.append((target, waiting, log))
            wait_for(lambda: 'queued writer ticket' in log.read_text(), 'second holder did not queue')
            require(not target.is_mount(), 'waiting holder attached before grant return')
            waiting.terminate()
            status = waiting.wait(timeout=18)
            print(f'interrupted writer status {status}: {log.read_text().strip()}', flush=True)
            sp.run(['umount', first[0]], timeout=10, check=True)
            require(first[1].wait(timeout=15) == 0, f'first holder handback failed: {first[2].read_text()}')
            third = start_mount(3, '--handoff-timeout', '4')
            mounted.append(third)
            require(status == 1 and 'withdrawal committed; no filesystem mounted' in log.read_text(),
                    'second holder did not confirm exact withdrawal')
            require((third[0] / 'source').read_bytes() == DATA, 'replacement saw wrong bytes')
            sp.run(['umount', third[0]], timeout=10, check=True)
            require(third[1].wait(timeout=15) == 0, f'third holder handback failed: {third[2].read_text()}')
            require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                    'queue withdrawal changed the filesystem')
            print('cluster FUSE: interrupted ticket withdrew; distinct successor read exact bytes', flush=True)
            return
        if args.mount_refused:
            target, argv = mount_cmd(1)
            before = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
            # /dev/null passes the adapter's character-device check but Linux
            # will not accept it as a FUSE connection. Limit the substitution
            # to this one child; the successor uses the real FUSE device.
            failed = sp.run(['unshare', '--mount', '--propagation', 'private',
                             'sh', '-ec', 'mount --bind /dev/null /dev/fuse; exec "$@"',
                             'fuse-refusal', args.cli, *argv],
                            capture_output=True, timeout=16, check=False)
            print(f'kernel mount refusal: {failed.stderr.decode(errors="replace").strip()}', flush=True)
            require(failed.returncode == 1 and not target.is_mount(), 'failed FUSE setup served a mount')
            target, argv = mount_cmd(2)
            with (args.work / 'holder-2.log').open('wb') as out:
                client = sp.Popen([args.cli, *argv], stdout=out, stderr=out)
            log = args.work / 'holder-2.log'
            mounted.append((target, client, log))
            def ready_successor():
                require(client.poll() is None, f'unused grant blocked replacement: {log.read_text()}')
                return target.is_mount()
            wait_for(ready_successor, 'replacement failed to mount', seconds=16)
            require((target / 'source').read_bytes() == DATA, 'replacement saw wrong bytes')
            sp.run(['umount', target], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'second holder handback failed: {log.read_text()}')
            require(all(fingerprint(seeded[i][1][0]) == before[i] for i in SLOTS),
                    'mount refusal changed member data')
            print('cluster FUSE: unused grant returned after kernel refused setup; successor read exact bytes',
                  flush=True)
            return
        if args.virtiofs:
            from virtiofs import run as guest

            def cut():
                leader = next(i for i in SLOTS if reported(i, 'confirmed a fresh majority'))
                for i in SLOTS:
                    if i != leader:
                        proc, _ = running.pop(i)
                        proc.kill()
                        proc.wait(timeout=5)

            def restore():
                for i in SLOTS:
                    if i not in running:
                        start('virtiofs-restored', i)
                wait_for(lambda: ready(0), 'majority did not return after virtiofs cut')

            def successor(expected, *additional):
                mount, client, log = start_mount(2, *additional)
                mounted.append((mount, client, log))
                require(os.listdir(mount) == ['renamed'] and (mount / 'renamed').read_bytes() == expected,
                        'a second authenticated FUSE holder did not read the exact guest state')
                sp.run(['umount', mount], timeout=10, check=True)
                require(client.wait(timeout=15) == 0, f'second holder handback failed: {log.read_text()}')

            previous = 0
            members = {}

            def arm_lost_reply():
                nonlocal previous
                previous = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == previous for i in SLOTS),
                         'before-cut applied indices did not settle')
                members.update({i: fingerprint(seeded[i][1][0]) for i in SLOTS})
                cutting.set()

            def lost_decision():
                wait_for(lambda: all(boundary(i)['committed']['index'] == previous + 1 for i in SLOTS),
                         'expected one edit and no return after the lost reply')
                wait_for(lambda: not dropped.empty(), 'no protected reply discarded')
                with dropped.mutex:
                    exchanges = list(dropped.queue)
                require(any(n > 68 for _, n in exchanges), f'no protected edit reply: {exchanges}')
                selected = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                require(all(selected[i] != members[i] for i in SLOTS), 'edit missing on a member')
                cutting.clear()
                return selected, exchanges

            def verify_lost_reply():
                selected, exchanges = lost_decision()
                stop()
                restore()
                floor = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == floor for i in SLOTS),
                         'cold voters did not settle')
                target, argv = mount_cmd(2)
                refused = lab.run(*argv, check=False)
                witness = (f'outstanding reservations at applied index {floor + 1}:'
                           f' holder={"aa" * 16} incarnation=1 grant=1 mode=write recall-requested=false;')
                require(refused.returncode == 1 and not target.is_mount()
                        and witness.encode() in refused.stderr,
                        f'cold successor did not name the blocked reservation: {refused.stderr!r}')
                wait_for(lambda: all(boundary(i)['committed']['index'] == floor + 1 for i in SLOTS),
                         'successor attempt committed something besides Busy')
                require(all(fingerprint(seeded[i][1][0]) == selected[i] for i in SLOTS),
                        'successor refusal changed a sealed member')
                print(witness, flush=True)
                print(f'cluster virtiofs: committed edit reply lost {exchanges}; VM stopped, successor fenced',
                      flush=True)

            retry_members = {}

            def begin_retry():
                selected, exchanges = lost_decision()
                retry_members.update(selected)
                print(f'cluster virtiofs: committed edit reply lost {exchanges}; retrying exact request', flush=True)

            def verify_retry():
                require(all(boundary(i)['committed']['index'] == previous + 1 and
                            fingerprint(seeded[i][1][0]) == retry_members[i] for i in SLOTS),
                        'guest fsync appended or republished the already committed edit')

            lost = (arm_lost_reply, verify_lost_reply) if args.virtiofs_lost_reply else None
            retry = (arm_lost_reply, begin_retry, verify_retry) if args.virtiofs_retry else None
            def recall(expected, stale_probe):
                mount, client, log = start_mount(2, '--handoff-timeout', '15')
                mounted.append((mount, client, log))
                require('queued writer ticket' in log.read_text(), 'successor never queued a recall')
                floor = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == floor for i in SLOTS),
                         'successor grant did not settle')
                selected = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                stale_probe()
                require(all(boundary(i)['committed']['index'] == floor and
                            fingerprint(seeded[i][1][0]) == selected[i] for i in SLOTS),
                        'old guest advanced the journal or changed any member')
                require(os.listdir(mount) == ['renamed'] and (mount / 'renamed').read_bytes() == expected,
                        'successor did not select the exact guest state')
                sp.run(['umount', mount], timeout=10, check=True)
                require(client.wait(timeout=15) == 0, f'second holder handback failed: {log.read_text()}')

            guest(args, ['cluster', 'filesystem-guest', *holder_options(1)], cut, restore, successor,
                  lost, recall if args.virtiofs_recall else None, retry)
            return
        mount, client, log = start_mount(1)
        mounted.append((mount, client, log))
        def mirrored_generation(slot):
            slots = root_slots(seeded[slot][1][0])
            return max((root_generation(s) for s, copy in zip(slots[:2], slots[2:])
                        if s == copy), default=0)

        if args.reclaim_follower:
            base = mirrored_generation(2)
            leader = next(i for i in (1, 3) if reported(i, 'confirmed a fresh majority'))
            large_peer = 4 - leader
            def kill(slot):
                proc, _ = running.pop(slot)
                proc.kill()
                proc.wait(timeout=5)

            def mirrored_small(minimum):
                reported(2, 'holder service on')
                return mirrored_generation(2) >= minimum

            with (mount / 'source').open('r+b', buffering=0) as opened:
                held = os.fstat(opened.fileno()).st_ino
                expected = DATA
                for i in range(1, 97):
                    if i == 11:
                        # Give the voter a committed suffix larger than its
                        # entire append arena before starting cold catch-up.
                        wait_for(lambda: mirrored_small(base + i), 'small member did not finish its first reuse')
                        kill(2)
                    if i == 81:
                        start('reclaim-catchup', 2)
                        wait_for(lambda: ready(0) and mirrored_small(base + i + 1),
                                 'small voter did not replay the committed suffix', seconds=22)
                        term = boundary(large_peer)['committed']['leader_id']
                        kill(leader)
                        wait_for(lambda: ready(term, (2, large_peer)),
                                 'returned small follower did not form a new majority', seconds=22)
                        require(os.pread(opened.fileno(), len(expected)+1, 0) == expected,
                                'majority lost fsynced bytes after leader cut')
                        print('remaining large and small voters recovered the fsynced bytes after the leader cut', flush=True)
                    patch = i.to_bytes(4, 'little') + b'QA'
                    require(os.pwrite(opened.fileno(), patch, 7) == len(patch), 'short sustained overwrite')
                    os.fsync(opened.fileno())
                    expected = DATA[:7] + patch + DATA[13:]
                require(os.pread(opened.fileno(), len(expected)+1, 0) == expected, 'wrong final overwrite data')
                require(os.fstat(opened.fileno()).st_ino == held, 'reclaimed overwrite changed the inode')
                wait_for(lambda: mirrored_small(base + 98), 'small voter did not mirror the final edit')
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'writer did not return after degraded writes: {log.read_text()}')
            stop()
            for i in SLOTS:
                start('reclaim-final-cold', i)
            wait_for(lambda: ready(0), 'no fresh majority after reclaim and failover')
            replacement, owner, log = start_mount(2)
            mounted.append((replacement, owner, log))
            require((replacement / 'source').read_bytes() == expected, 'cold replacement lost reclaimed bytes')
            sp.run(['umount', replacement], timeout=10, check=True)
            require(owner.wait(timeout=15) == 0, f'cold replacement did not return: {log.read_text()}')
            print('96 fsynced overwrites; smaller voter reused its slots, caught up and served through failover', flush=True)
            return

        if args.exhaust_overwrite:
            base = {slot: mirrored_generation(slot) for slot in SLOTS}
            require(all(base.values()), 'seed must have mirrored roots')
            with (mount / 'source').open('r+b', buffering=0) as opened:
                before = os.fstat(opened.fileno())
                require(opened.read() == DATA, 'wrong low-space seed')
                expected = DATA
                for i in range(16):
                    patch = (i + 1).to_bytes(4, 'little') + b'QA'
                    previous = max(boundary(slot)['committed']['index'] for slot in SLOTS)
                    wait_for(lambda: all(boundary(slot)['committed']['index'] == previous for slot in SLOTS),
                             'not all voters reached the last acknowledged edit')
                    images = {slot: fingerprint(seeded[slot][1][0]) for slot in SLOTS}
                    if args.exhaust_reply_cut and i == 7:
                        cutting.set()
                        fail_with(errno.EIO, lambda: os.pwrite(opened.fileno(), patch, 7),
                                  'a cut refusal reached Linux')
                        cutting.clear()
                        wait_for(lambda: all(boundary(slot)['committed']['index'] == previous + 1 for slot in SLOTS),
                                 'cut refusal did not commit exactly once')
                        require(any(n > 68 for _, n in dropped.queue), 'no protected refusal reply discarded')
                        fail_with(errno.EIO, lambda: os.pread(opened.fileno(), len(expected), 0),
                                  'unknown refusal did not keep the holder pinned')
                        os.fsync(opened.fileno())
                        require(all(boundary(slot)['committed']['index'] == previous + 1 for slot in SLOTS),
                                'resolving the lost refusal proposed another record')
                        previous += 1
                        print('lost reply stayed pending until fsync resolved the exact refusal', flush=True)
                    try:
                        written = os.pwrite(opened.fileno(), patch, 7)
                    except OSError as exc:
                        print(f'write {i + 1}: errno {exc.errno} ({exc.strerror})', flush=True)
                        require(i > 0 and exc.errno == errno.ENOSPC, 'full cluster failed without a definite ENOSPC')
                        break
                    require(written == len(patch), 'short write before space exhaustion')
                    os.fsync(opened.fileno())
                    # A durable commit index can be persisted before the
                    # follower applies the edit. Wait for its actual root.
                    wait_for(lambda: all(mirrored_generation(slot) == base[slot] + i + 2
                                         for slot in SLOTS), 'edit was not mirrored on each member')
                    expected = DATA[:7] + patch + DATA[13:]
                else:
                    raise RuntimeError('did not exhaust append space')
                wait_for(lambda: all(boundary(slot)['committed']['index'] == previous + 1 for slot in SLOTS),
                         'refused write was not one committed result')
                fail_with(errno.ENOSPC, lambda: os.ftruncate(opened.fileno(), len(expected) + 1),
                          'full truncate did not use a new operation after the refusal')
                wait_for(lambda: all(boundary(slot)['committed']['index'] == previous + 2 for slot in SLOTS),
                         'refused truncate was not one committed result')
                require(all(fingerprint(seeded[slot][1][0]) == images[slot] for slot in SLOTS),
                        'a refused edit wrote the member')
                require(os.pread(opened.fileno(), len(expected) + 1, 0) == expected,
                        'refusal stranded reads or changed bytes')
                require(os.fstat(opened.fileno()).st_ino == before.st_ino, 'inode changed at ENOSPC')
                os.fsync(opened.fileno())
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'full holder did not return: {log.read_text()}')
            stop()
            for i in SLOTS:
                start('full-cold', i)
            wait_for(lambda: ready(0), 'no fresh majority after capacity refusal')
            replacement, owner, log = start_mount(2)
            mounted.append((replacement, owner, log))
            require((replacement / 'source').read_bytes() == expected, 'full cluster lost acknowledged bytes')
            sp.run(['umount', replacement], timeout=10, check=True)
            require(owner.wait(timeout=15) == 0, f'full replacement did not return: {log.read_text()}')
            print('cluster serving and returning the grant after confirmed ENOSPC', flush=True)
            return
        if args.measure_overwrite:
            with (mount / 'source').open('r+b', buffering=0) as opened:
                before = os.fstat(opened.fileno())
                require(opened.read() == DATA, 'wrong benchmark seed')
                samples = []
                wall = time.monotonic_ns()
                for i in range(8 + args.measure_overwrite):
                    if i == 8:
                        wall = time.monotonic_ns()
                    patch = (i + 1).to_bytes(4, 'little') + b'QA'
                    t0 = time.monotonic_ns()
                    require(os.pwrite(opened.fileno(), patch, 7) == len(patch), 'short measured write')
                    os.fsync(opened.fileno())
                    if i >= 8:
                        samples.append(time.monotonic_ns() - t0)
                elapsed = time.monotonic_ns() - wall
                expected = DATA[:7] + patch + DATA[13:]
                require(os.pread(opened.fileno(), len(expected) + 1, 0) == expected,
                        'incorrect payload or guard after measured writes')
                require(os.fstat(opened.fileno()).st_ino == before.st_ino, 'write changed inode')
            ordered = sorted(samples)
            print(f'overwrite+fsync: {len(samples) * 1e9 / elapsed:.3f} pairs/s; '
                  f'p95 {ordered[(95 * len(samples) + 99) // 100 - 1] / 1e6:.3f} ms', flush=True)
            floor = max(boundary(i)['committed']['index'] for i in SLOTS)
            wait_for(lambda: all(boundary(i)['committed']['index'] == floor for i in SLOTS),
                     'replicas did not commit the measured writes')
            sp.run(['umount', mount], timeout=10, check=True)
            require(client.wait(timeout=15) == 0, f'timed holder did not return: {log.read_text()}')
            stop()
            for i in SLOTS:
                start('measured-cold', i)
            wait_for(lambda: ready(0), 'no fresh majority after measured writes')
            replacement, owner, log = start_mount(2)
            mounted.append((replacement, owner, log))
            require((replacement / 'source').read_bytes() == expected, 'cold mounted guard or data changed')
            sp.run(['umount', replacement], timeout=10, check=True)
            require(owner.wait(timeout=15) == 0, f'replacement did not return: {log.read_text()}')
            print('distinct holder verified cold bytes after all voters reopened', flush=True)
            return
        def slot_is_free():
            # RELEASEDIR is asynchronous with close(2).
            with slot.open('rb') as fd:
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return False
                return True

        if args.directory_capacity:
            check_directory_capacity(mount, args.directory_capacity, slot_is_free)
        if args.directory_timing:
            sp.run([args.directory_probe, mount], check=True, timeout=160)
            if args.directory_timing == 'configured':
                wait_for(slot_is_free, 'timed anchor release kept the host cell')
        guards = CAPACITY_GUARDS if args.directory_capacity or args.directory_timing else (['alias', 'occupied'] if args.rename_preflight else [])
        initial = sorted([*guards, 'source'])
        renamed = sorted([*guards, 'destination'])
        captured = None
        if not (args.overwrite or args.resize):
            if args.directory_host_ram:
                neighbor.mount('first')
                with ExitStack() as reads:
                    neighbor.read(reads, 'reserved')
                    ram['assert_locked'](slot, True)
                    fail_with(errno.ENOMEM, lambda: os.listdir(mount),
                              'cluster directory captured despite a full host slot')
                    require((mount / 'source').read_bytes() == DATA,
                            'RAM refusal affected direct clustered file reads')
                    neighbor.assert_status('reserved', True)
                neighbor.export()
                ram['assert_locked'](slot, False)
            require(os.listdir(mount) == initial, 'wrong initial directory')
            captured = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
            directory.callback(os.close, captured)
            require(os.listdir(captured) == initial, 'wrong initial open capture')
            if args.shared_directories:
                # Leave one handle free for fresh listings after the rename.
                for _ in range(63):
                    extra_directories.append(os.open(mount, os.O_RDONLY | os.O_DIRECTORY))
                def check_full():
                    os.close(os.open(mount, os.O_RDONLY | os.O_DIRECTORY))
                fail_with(errno.EMFILE, check_full, 'directory handle limit was not enforced')
                os.close(extra_directories.pop())
            if args.directory_host_ram:
                ram['assert_locked'](slot, True)
                neighbor.mount('second')
                with ExitStack() as reads:
                    neighbor.read(reads, 'bypassed')
                    require(os.listdir(captured) == initial, 'local read changed the open capture')
                print('cluster directory and ordinary FUSE obeyed the same host slot', flush=True)
        if args.rename_preflight:
            before = {i: (boundary(i), fingerprint(seeded[i][1][0])) for i in SLOTS}
            os.rename(mount / 'source', mount / 'alias')
            fail_with(errno.EOPNOTSUPP, lambda: os.rename(mount / 'source', mount / 'occupied'),
                      'rename replaced a distinct openable inode')
            fail_with(errno.ENOENT, lambda: os.rename(mount / 'missing', mount / 'destination'),
                      'rename admitted a missing source')
            require((mount / 'alias').stat().st_ino == (mount / 'source').stat().st_ino
                    and (mount / 'occupied').read_bytes() == b'independent inode',
                    'rename preflight changed a guarded inode')
            for i in SLOTS:
                current = (boundary(i), fingerprint(seeded[i][1][0]))
                require(current[0]['committed']['index'] == before[i][0]['committed']['index']
                        and current[1] == before[i][1], 'no-op/refused rename changed selected member')
            print('cluster FUSE rename preflight preserved aliases and refused replacement and absent source', flush=True)
        expected = DATA[:7] + b'QUORUM' + DATA[13:] if args.overwrite else DATA
        writable = args.overwrite or args.resize
        dest = 'source' if writable else 'destination'
        if args.resize:
            expected = DATA + bytes(33)
        with (mount / 'source').open('r+b' if writable else 'rb', buffering=0) as opened:
            ino = os.fstat(opened.fileno()).st_ino
            require(opened.read() == DATA, 'initial clustered read mismatch')
            if streams is not None:
                # More observations than fit into one connection must rotate
                # through fresh authentications without a handshake per read.
                starting = streams.count()
                for _ in range(64):
                    require(os.pread(opened.fileno(), len(DATA), 0) == DATA,
                            'sequential verified read changed bytes')
                now = streams.count()
                new_connections = now - starting
                require(2 <= new_connections <= 8,
                        f'expected bounded reuse and rotation across 64 observations: {starting} -> {now}')
                require(streams.disconnect() >= 1, 'no warm observation stream to disconnect')
                require(os.pread(opened.fileno(), len(DATA), 0) == DATA and streams.count() > now,
                        'a disconnected observation stream did not reconnect')
                now = streams.count()
                time.sleep(.15)
                require(os.pread(opened.fileno(), len(DATA), 0) == DATA and streams.count() > now,
                        'an idle stream failed to rotate')
                print(f'64 verified reads used {new_connections} new TLS connections; disconnect and idle expiry recovered', flush=True)

            if args.overwrite:
                fail_with(errno.EFBIG, lambda: os.pwrite(opened.fileno(), b'x', 4032),
                          'out-of-range overwrite was admitted')
                # Identical bytes are a durable successful operation even
                # though the logical root is unchanged.
                require(os.pwrite(opened.fileno(), DATA[:2], 0) == 2, 'identical overwrite failed')
                os.fsync(opened.fileno())
            if args.resize:
                fd = opened.fileno()
                path = mount / 'source'
                fail_with(errno.EFBIG, lambda: os.ftruncate(fd, 4033), 'oversized truncate was admitted')
                require(os.pwrite(fd, b'GAP', len(DATA) + 17) == 3, 'short extending pwrite')
                require(os.pread(fd, len(DATA) + 21, 0) == DATA + bytes(17) + b'GAP', 'pwrite gap was not zero')
                os.truncate(path, len(DATA))
                require(os.fstat(fd).st_size == len(DATA), 'path truncate did not resize retained inode')
                with path.open('wb', buffering=0) as truncated:
                    require(os.fstat(truncated.fileno()).st_ino == ino, 'O_TRUNC changed inode')
                    require(os.pread(fd, 1, 0) == b'', 'O_TRUNC did not clear the retained inode')
                    require(truncated.write(DATA) == len(DATA), 'short write after O_TRUNC')
                require(os.pread(fd, len(DATA), 0) == DATA, 'open inode missed rewritten bytes')
                os.fsync(fd)
                base = max(boundary(i)['committed']['index'] for i in SLOTS)
                wait_for(lambda: all(boundary(i)['committed']['index'] == base for i in SLOTS),
                         'size preflight did not settle on all voters')
            def mutate():
                if args.overwrite:
                    require(os.pwrite(opened.fileno(), b'QUORUM', 7) == 6, 'short clustered overwrite')
                elif args.resize:
                    os.ftruncate(opened.fileno(), len(expected))
                else:
                    os.rename(mount / 'source', mount / 'destination')

            if args.reply_cut:
                previous = max(boundary(i)['committed']['index'] for i in SLOTS)
                cutting.set()
                fail_with(errno.EIO, mutate, 'a dropped mutation reply reached FUSE')
                cutting.clear()
                # The holder is still pending. Observe neither local bytes
                # nor a fresh mutation, even though its network is restored.
                fail_with(errno.EIO, lambda: os.pread(opened.fileno(), len(DATA), 0),
                          'pending holder served an existing FD')
                fail_with(errno.EIO,
                          (lambda: os.pwrite(opened.fileno(), b'OTHER!', 7)) if args.overwrite
                          else (lambda: os.ftruncate(opened.fileno(), len(expected) - 1)) if args.resize
                          else (lambda: os.rename(mount / 'source', mount / 'other')),
                          'pending holder admitted different operands')
                wait_for(lambda: all(boundary(i)['committed']['index'] == previous + 1 for i in SLOTS),
                         'the dropped mutation did not commit exactly one log entry')
                exchanges = []
                while True:
                    try:
                        exchanges.append(dropped.get_nowait())
                    except Empty:
                        break
                require(any(n > 68 for _, n in exchanges), f'no protected reply discarded: {exchanges}')
                require(all(fingerprint(seeded[i][1][0]) != seeded[i][1][1] for i in SLOTS),
                        'committed mutation was not published by all members')
                fingerprints = {i: fingerprint(seeded[i][1][0]) for i in SLOTS}
                if args.reply_cut == 'abandon':
                    opened.close()
                    directory.close()
                    sp.run(['umount', mount], timeout=10, check=True)
                    require(client.wait(timeout=15) != 0 and 'operation would block' in log.read_text(),
                            f'unresolved mount returned its grant: {log.read_text()}')
                    require(all(boundary(i)['committed']['index'] == previous + 1 for i in SLOTS),
                            'unmount started a return while the write outcome was unknown')
                    stop()
                    for i in SLOTS:
                        start('blocked-cold', i)
                    wait_for(lambda: ready(0) and all(
                        boundary(i)['committed']['index'] >= previous + 1 for i in SLOTS),
                        'no fresh majority after holder loss')
                    floor = max(boundary(i)['committed']['index'] for i in SLOTS)
                    wait_for(lambda: all(boundary(i)['committed']['index'] == floor for i in SLOTS),
                             'cold voters did not settle')
                    target, argv = mount_cmd(2)
                    refused = lab.run(*argv, check=False)
                    require(refused.returncode == 1 and not target.is_mount()
                            and b'filesystem writer is blocked' in refused.stderr,
                            f'replacement grant was not blocked: {refused.stderr!r}')
                    diagnostic = (f'outstanding reservations at applied index {floor + 1}:'
                                  f' holder={"aa" * 16} incarnation=1 grant=1 mode=write recall-requested=false;')
                    require(diagnostic.encode() in refused.stderr,
                            f'exact old reservation not reported: {refused.stderr!r}')
                    wait_for(lambda: all(boundary(i)['committed']['index'] == floor + 1 for i in SLOTS),
                             'inspection proposed something besides the Busy attempt')
                    print(diagnostic, flush=True)
                    # Busy is a decided acquisition, not a return or a mutation.
                    require(all(fingerprint(seeded[i][1][0]) == fingerprints[i] for i in SLOTS),
                            'replacement attempt rewrote the sealed filesystem')
                    print(f'unresolved reply {exchanges}: kernel stopped, replacement still fenced', flush=True)
                    return
                os.fsync(captured if captured is not None else opened.fileno())
                if captured is not None:
                    require(os.pread(opened.fileno(), len(expected), 0) == expected,
                            'directory fsync left the rename request pending')
                require(all(boundary(i)['committed']['index'] == previous + 1
                            and fingerprint(seeded[i][1][0]) == fingerprints[i] for i in SLOTS),
                        'exact retry appended or republished the mutation')
                if args.resize:
                    fail_with(errno.EIO,
                              lambda: os.pwritev(opened.fileno(), [b'APP'], 0, os.RWF_APPEND),
                              'append used the stale kernel EOF after resize recovery')
                    require(os.pread(opened.fileno(), len(expected) + 3, 0) == expected,
                            'refused post-recovery append changed file bytes')
                via = 'directory fsync' if captured is not None else 'file fsync'
                print(f'lost reply {exchanges}: {via} did not republish the committed edit', flush=True)
            else:
                mutate()
            if captured is not None:
                os.fsync(captured)
                require(os.listdir(mount) == renamed, 'fresh directory missed rename')
                require(os.listdir(captured) == initial, 'open directory changed its capture')
            if not writable:
                require(not (mount / 'source').exists(), 'old clustered name still visible')
            require((mount / dest).stat().st_ino == ino, 'mutation changed inode identity')
            require((mount / dest).read_bytes() == expected, 'wrong bytes after mutation')
            require(os.pread(opened.fileno(), len(expected), 0) == expected, 'pre-existing FD lost bytes')
            os.fsync(opened.fileno())
            spare = next(i for i in SLOTS if reported(i, 'confirmed a fresh majority'))
            for i in SLOTS:
                if i != spare:
                    p, _ = running.pop(i)
                    p.kill()
                    p.wait(timeout=5)
            try:
                os.pread(opened.fileno(), len(DATA), 0)
            except OSError as exc:
                require(exc.errno == errno.EIO, f'minority read returned {exc}')
            else:
                raise RuntimeError('minority served a retained FD')
            if writable:
                fail_with(errno.EIO, lambda: os.pwrite(opened.fileno(), b'NO', 0), 'minority admitted a write')
            if args.resize:
                fail_with(errno.EIO, lambda: os.ftruncate(opened.fileno(), 0), 'minority admitted truncate')
            if captured is not None:
                fail_with(errno.EIO, lambda: os.fsync(captured), 'minority acknowledged directory fsync')
                fail_with(errno.EIO, lambda: os.listdir(captured), 'minority served a retained directory')
                fail_with(errno.EIO, lambda: os.listdir(mount), 'minority served a new directory')
        # Preserve the mounted client across a full process restart; do not
        # acquire a fresh grant until an authenticated return has committed.
        floor = max(boundary(i)['committed']['index'] for i in SLOTS)
        stop()
        for i in SLOTS:
            start('mounted-cold', i)
        wait_for(lambda: ready(0) and all(boundary(i)['committed']['index'] >= floor for i in SLOTS), 'no majority after mounted cold restart')
        require((mount / dest).read_bytes() == expected, 'cold mounted content mismatch')
        if captured is not None:
            os.fsync(captured)
            require(os.listdir(captured) == initial and os.listdir(mount) == renamed,
                    'directory capture and fresh listing did not resume after cold restart')
            if args.shared_directories:
                require(all(os.listdir(fd) == initial for fd in extra_directories),
                        'an equal capture changed across rename and cold voter restart')
                while extra_directories:
                    os.close(extra_directories.pop())
                require(os.listdir(captured) == initial and os.listdir(mount) == renamed,
                        'closing equal captures changed the last handle or fresh listing')
                print('cluster FUSE kept 64 directory handles bounded and preserved independent captures', flush=True)
            directory.close()
            if args.directory_host_ram:
                wait_for(slot_is_free, 'last directory release kept the host cell')
                neighbor.export()
                neighbor.mount('third')
                with ExitStack() as reads:
                    neighbor.read(reads, 'reserved')
                    fail_with(errno.ENOMEM, lambda: os.listdir(mount),
                              'cluster directory could not release and reacquire its reservation')
                neighbor.export()
                require(os.listdir(mount) == renamed, 'same clustered mount could not reacquire its cell')
                wait_for(slot_is_free, 'new directory release kept the host cell')
                print('last clustered directory release returned the slot without unmount or grant return', flush=True)
            print('cluster FUSE directory capture, minority refusal, and cold recovery passed', flush=True)
        sp.run(['umount', mount], timeout=10, check=True)
        require(client.wait(timeout=15) == 0, f'authenticated handback failed: {log.read_text()}')
        mount2, client2, log2 = start_mount(2)
        mounted.append((mount2, client2, log2))
        require((mount2 / dest).read_bytes() == expected, 'returned grant did not hand off selected namespace')
        if args.directory_capacity or args.directory_timing:
            require(os.listdir(mount2) == renamed, 'successor did not reopen the exact directory')
        if args.rename_preflight:
            require((mount2 / 'alias').stat().st_ino == (mount2 / dest).stat().st_ino
                    and (mount2 / 'occupied').read_bytes() == b'independent inode',
                    'handback changed preflight guard inodes')
        sp.run(['umount', mount2], timeout=10, check=True)
        require(client2.wait(timeout=15) == 0, f'replacement handback failed: {log2.read_text()}')
        print(f'cluster FUSE {"resize" if args.resize else "overwrite" if args.overwrite else "rename"}, retained FD, minority EIO, cold readback and committed handback passed', flush=True)
    finally:
        while extra_directories:
            os.close(extra_directories.pop())
        directory.close()
        for mount, client, _ in reversed(mounted):
            if mount.is_mount():
                sp.run(['umount', '-l', mount], timeout=5, check=False)
            if client.poll() is None:
                client.kill()
                client.wait(timeout=5)
        stop()
        stack.close()
    for i in SLOTS:
        member, common = lab.member(i)
        require(fingerprint(member) != seeded[i][1][1], 'committed mutation missing on member')
        lab.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}', *common, '--root', root,
                '--slot', str(i), '--state-dir', journal(i))


if __name__ == '__main__':
    main()
