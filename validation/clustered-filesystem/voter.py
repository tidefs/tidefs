#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise installed three-voter admission and cold restart on real members."""
import argparse
import errno
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess as sp
import time

from seed import DATA, FS, POOL, Lab, durable, fingerprint, require

SLOTS = (1, 2, 3)
ADDRS = [f'127.0.0.1:{port}' for port in (17651, 17652, 17653)]


def wait_for(test, reason, seconds=12):
    until = time.monotonic() + seconds
    while not test():
        require(time.monotonic() < until, reason)
        time.sleep(.05)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
    p.add_argument('work', type=lambda path: Path(path).resolve())
    p.add_argument("--mounted", action="store_true", help="exercise real quorum FUSE I/O and clean handback")
    args = p.parse_args()
    require(os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net'),
            'run only in an isolated network namespace')
    sp.run(['ip', 'link', 'set', 'lo', 'up'], check=True, timeout=5)
    os.umask(0o077)
    args.work.mkdir()
    lab = Lab(args.cli, args.work)
    certs = args.work / 'certs'
    certs.mkdir()
    fixtures = Path(__file__).resolve().parents[1] / 'clustered-ublk-cut' / 'run.py'
    runpy.run_path(str(fixtures))['certificates'](certs)

    def journal(i):
        return args.work / f'journal-{i}'

    def certificate(name):
        return certs / name

    def enroll(i, slot):
        lab.init(i)
        with lab.mounted(i) as mount:
            durable(mount / 'source', DATA)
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

    if not args.mounted:
        return

    def mount_cmd(number):
        target = args.work / f'cluster-mount-{number}'
        state = args.work / f'holder-{number}'
        target.mkdir(exist_ok=True)
        state.mkdir(mode=0o700, exist_ok=True)
        return target, ['cluster', 'filesystem-mount', target, '--pool-id', POOL,
                        '--dataset-id', FS, '--root', root, '--holder-id', ('aa' if number == 1 else 'bb') * 16,
                        '--holder-incarnation', '1', '--state-dir', state, '--ca', certificate('ca.der'),
                        '--holder-certificate', certificate(f'w{number}.der'), '--holder-key', certificate(f'w{number}.key'),
                        '--service-address', *[f'127.0.0.1:{17660 + slot}' for slot in SLOTS],
                        '--service-name', 's1', 's2', 's3', '--service-incarnation', '1', '1', '1',
                        '--service-certificate', *[certificate(f's{slot}.der') for slot in SLOTS]]

    def start_mount(number):
        target, argv = mount_cmd(number)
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
    try:
        floor = max(boundary(i)['committed']['index'] for i in SLOTS)
        for i in SLOTS:
            start('mounted', i)
        wait_for(lambda: ready(0) and all(boundary(i)['committed']['index'] >= floor for i in SLOTS), 'no voter majority for mounted workload')
        mount, client, log = start_mount(1)
        mounted.append((mount, client, log))
        with (mount / 'source').open('rb', buffering=0) as opened:
            ino = os.fstat(opened.fileno()).st_ino
            require(opened.read() == DATA, 'initial clustered read mismatch')
            os.rename(mount / 'source', mount / 'destination')
            require(not (mount / 'source').exists(), 'old clustered name still visible')
            require((mount / 'destination').stat().st_ino == ino, 'rename changed inode identity')
            require((mount / 'destination').read_bytes() == DATA, 'new clustered name has wrong data')
            require(os.pread(opened.fileno(), len(DATA), 0) == DATA, 'pre-existing FD lost renamed inode')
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
        # Preserve the mounted client across a full process restart; do not
        # acquire a fresh grant until an authenticated return has committed.
        floor = max(boundary(i)['committed']['index'] for i in SLOTS)
        stop()
        for i in SLOTS:
            start('mounted-cold', i)
        wait_for(lambda: ready(0) and all(boundary(i)['committed']['index'] >= floor for i in SLOTS), 'no majority after mounted cold restart')
        require((mount / 'destination').read_bytes() == DATA, 'cold mounted content mismatch')
        sp.run(['umount', mount], timeout=10, check=True)
        require(client.wait(timeout=15) == 0, f'authenticated handback failed: {log.read_text()}')
        mount2, client2, log2 = start_mount(2)
        mounted.append((mount2, client2, log2))
        require((mount2 / 'destination').read_bytes() == DATA, 'returned grant did not hand off selected namespace')
        sp.run(['umount', mount2], timeout=10, check=True)
        require(client2.wait(timeout=15) == 0, f'replacement handback failed: {log2.read_text()}')
        print('cluster FUSE rename, retained FD, minority EIO, cold readback and committed handback passed', flush=True)
    finally:
        for mount, client, _ in reversed(mounted):
            if mount.is_mount():
                sp.run(['umount', '-l', mount], timeout=5, check=False)
            if client.poll() is None:
                client.kill()
                client.wait(timeout=5)
        stop()
    for i in SLOTS:
        member, common = lab.member(i)
        require(fingerprint(member) != seeded[i][1][1], 'committed mutation missing on member')
        lab.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}', *common, '--root', root,
                '--slot', str(i), '--state-dir', journal(i))


if __name__ == '__main__':
    main()
