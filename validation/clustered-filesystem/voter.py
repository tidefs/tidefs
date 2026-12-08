#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise installed three-voter admission and cold restart on real members."""
import argparse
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
                        '--writer-id', 'aa' * 16, '--writer-incarnation', '1',
                        '--writer-certificate', certificate('w1.der')])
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


if __name__ == '__main__':
    main()
