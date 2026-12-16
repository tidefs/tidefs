#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise unused writer recovery on three real voters and Linux ublk."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
from queue import Queue
import re
import signal
import subprocess as sp
import sys
from threading import Event
import time

from run import WRITERS, block_credentials, offers_alpn, require, volume_deployment

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'clustered-filesystem'))
from reply_cut import DirectGrantReply, relays

SLOTS = (1, 2, 3)


def wait_for(test, reason, seconds=20):
    until = time.monotonic() + seconds
    while not (value := test()):
        require(time.monotonic() < until, reason)
        time.sleep(.025)
    return value


def stop(proc, sig=signal.SIGKILL):
    if proc.poll() is None:
        proc.send_signal(sig)
        proc.wait(timeout=12)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('work', type=Path)
    parser.add_argument('--control', action='store_true', help='require the old orphaned grant')
    parser.add_argument('--spent', action='store_true', help='kill after arm invalidation, before admission')
    parser.add_argument('--queued', action='store_true', help='cut the handoff offer with no older holder')
    args = parser.parse_args()
    require(sum((args.control, args.spent, args.queued)) <= 1, 'select one case')
    cli, work = args.cli.resolve(strict=True), args.work.resolve()
    os.umask(0o077)
    work.mkdir()
    sp.run(['ip', 'link', 'set', 'lo', 'up'], check=True)
    certs = work / 'certs'
    certs.mkdir()
    block_credentials(cli, certs, readers=0)

    def run(*cmd, success=True, stdout=sp.PIPE):
        result = sp.run([cli, *cmd], stdout=stdout, stderr=sp.PIPE, text=True, timeout=30)
        if success:
            require(result.returncode == 0, f'{cmd}: {result.stderr}')
        return result

    def key(name):
        return certs / 'hosts' / name / 'private.key'

    def ublk():
        return set(Path('/dev').glob('ublkb*'))

    def fingerprint(path):
        return path.stat().st_ino, path.read_bytes()

    target = 'tideunused/test'
    seed = work / 'seed'
    with seed.open('xb') as f:
        f.truncate(80 << 20)
    run('pool', 'create', 'tideunused', '--no-mount', '--file-devices', '--devices', seed)
    run('volume', 'create', target, '--size', str(16 << 20), '--devices', seed)
    report = json.loads(run('cluster', 'volume-seed', target, '--devices', seed).stdout)
    deployment = volume_deployment(cli, work / 'bundle', report, certs,
                                   [f'127.0.0.1:{17650 + i}' for i in SLOTS],
                                   [f'127.0.0.1:{17670 + i}' for i in SLOTS], WRITERS)
    base = ('--deployment', deployment)

    def identity(i):
        return (*base, '--holder', WRITERS[i - 1], '--private-key', key(f'w{i}'))

    def status(i=2, *, success=True):
        p = run('cluster', 'volume-status', *identity(i), '--json', success=success)
        return json.loads(p.stdout)

    def journal(i):
        return json.loads((work / f'v{i}/journal/image').read_bytes()[40:])

    def arm_name(i):
        return (f'delegation-{report["pool_id"]}-{report["dataset_id"]}-'
                f'{WRITERS[i - 1]}-0000000000000001.linux-ublk-unused-writer')

    def argv(i, state):
        return ('block', 'attach-writer', *identity(i), '--state-dir', state, '--socket', state / 'sock')

    def start_holder(stack, i, env=None, extra=()):
        state = work / f'w{i}'
        state.mkdir()
        log = state / 'log'
        with log.open('wb') as f:
            holder = sp.Popen([cli, *argv(i, state), *extra], stdout=f, stderr=sp.STDOUT, env=env)
        stack.callback(stop, holder)
        return holder, state, log

    def run_consumer(*argv):
        sp.run([work / 'consumer', *argv], timeout=15, check=True)

    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror',
            HERE / 'consumer.c', '-o', work / 'consumer'], check=True)
    with ExitStack() as stack:
        for i in SLOTS:
            slot = work / f'v{i}'
            slot.mkdir()
            (slot / 'imports').mkdir()
            path = slot / 'member'
            sp.run(['cp', '--sparse=always', seed, path], check=True)
            loop = sp.check_output(['losetup', '--find', '--show', path], text=True).strip()
            stack.callback(sp.run, ['losetup', '--detach', loop], check=True)
            (slot / 'device').write_text(loop)

        voters = {}

        def start_voters(stage, slots=SLOTS):
            for i in slots:
                slot = work / f'v{i}'
                cmd = [cli, 'cluster', 'volume-voter', '--deployment', voters_cfg, '--slot', str(i),
                       '--state-dir', slot / 'journal', '--devices', (slot / 'device').read_text(),
                       '--private-key', key(f'v{i}'), '--holder-service-key', key(f's{i}')]
                if stage == 'bootstrap':
                    cmd += ['--create']
                # Separate import lock directories, just as on separate nodes.
                # The holder proxy and voters bind different loopback addresses.
                with (slot / f'{stage}.log').open('wb') as log:
                    p = sp.Popen(['unshare', '-m', '--propagation', 'private', 'sh', '-ec',
                                  'mount --bind "$1" /run/tidefs/import; shift; exec "$@"', 'voter',
                                  slot / 'imports', *cmd], stdout=log, stderr=sp.STDOUT)
                stack.callback(stop, p)
                voters[i] = p

        def stop_voters():
            for p in voters.values():
                stop(p)
            voters.clear()

        # The deployment seal excludes addresses so voters can bind an
        # upstream address without changing their enrolled identities.
        voters_cfg = deployment.with_name('voters.toml')
        voters_cfg.write_text(deployment.read_text().replace('127.0.0.1:1767', '127.0.0.1:1766'))
        cutting, dropped = Event(), Queue()
        hold = DirectGrantReply(paused=True)
        stack.enter_context(relays(SLOTS, offers_alpn, cutting, dropped, hold=hold))
        start_voters('bootstrap')
        wait_for(lambda: status(success=False).get('status') == 'confirmed', 'voters did not bootstrap')
        guard, guard_state, guard_log = start_holder(stack, 1)
        wait_for(lambda: 'managed block endpoint serving' in guard_log.read_text(), 'initial writer did not serve')
        run_consumer('write-one', guard_state / 'sock', '1')
        stop(guard, signal.SIGTERM)
        require(guard.returncode == 0 and not status()['grants'], guard_log.read_text())
        original_disks = ublk()

        env = None
        if args.spent:
            cut = work / 'hold.so'
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                    HERE.parent / 'clustered-filesystem' / 'cut-journal.c', '-o', cut, '-ldl'], check=True)
            hold_path, reached = work / 'hold', work / 'reached'
            hold_path.touch(exist_ok=False)
            env = dict(os.environ, LD_PRELOAD=str(cut), TIDEFS_TEST_CUT_ARM=str(hold_path),
                       TIDEFS_TEST_CUT_TARGET=str(work / 'w2' / arm_name(2)),
                       TIDEFS_TEST_APPLY_HELD=str(reached))
        else:
            cutting.set()
        extra = ('--handoff-timeout', '45') if args.queued else ()
        dead, state, log = start_holder(stack, 2, env, extra)
        if args.spent:
            wait_for(reached.exists, 'durable arm invalidation was not reached')
        else:
            voter, size = dropped.get(timeout=20)
            print(f'withheld acquisition reply: voter {voter}, {size} bytes')
        require(dead.poll() is None and ublk() == original_disks, 'device admitted before cut')
        view = status()
        grant, = view['grants']
        require(grant['holder'] == WRITERS[1] and grant['mode'] == 'write' and
                not grant['recall_requested'] and view['own_pending_writer_ticket'] is None, view)
        serial = str(grant['serial'])
        recover = ('cluster', 'volume-recover-return', *identity(2), '--state-dir', state, '--grant', serial)

        def refuse(cmd, code, message):
            p = run(*cmd, success=False)
            require(p.returncode == code and message in p.stderr and not p.stdout,
                    f'expected {message!r}: {p.returncode} {p.stdout!r} {p.stderr!r}')

        unused = (*recover, '--unused-ublk')
        arm = state / arm_name(2)
        if not (args.control or args.spent):
            refuse(unused, 1, 'needs exclusive custody')
        stop(dead)
        cutting.clear()
        hold.resume.set()
        require(dead.returncode == -signal.SIGKILL and ublk() == original_disks, log.read_text())
        stop_voters()
        start_voters('minority', (1,))
        if args.control:
            refuse(recover, 1, 'no valid checkpoint')
        elif args.spent:
            refuse(unused, 1, 'no valid unused ublk writer record')
        else:
            saved = fingerprint(arm)
            refuse(unused, 2, 'recall unconfirmed')
            require(fingerprint(arm) == saved and not list(state.glob('*.returned')), 'minority changed custody')
        start_voters('cold', (2, 3))
        def cold_status():
            view = status(success=False)
            return view if view.get('status') == 'confirmed' else None

        cold = wait_for(cold_status, 'voters did not re-form')
        require(cold['grants'] == [grant] and cold['applied_index'] >= view['applied_index'], cold)
        if args.control or args.spent:
            if args.spent:
                refuse(unused, 1, 'no valid unused ublk writer record')
            refuse(recover, 1, 'no valid checkpoint')
            after = status()
            require(after['grants'] == [grant] and after['applied_index'] == cold['applied_index'], after)
            print('PASS: grant remains reserved across voter restart; no valid unused proof')
            return

        wrong = list(unused)
        wrong[wrong.index('--grant') + 1] = str(int(serial) + 1)
        refuse(wrong, 2, 'no exact committed stopped ublk writer grant')
        inode, exact = saved
        arm.write_bytes(exact[:-1] + bytes([exact[-1] ^ 1]))
        try:
            refuse(unused, 1, 'no valid unused ublk writer record')
        finally:
            arm.write_bytes(exact)
        require(fingerprint(arm) == (inode, exact), 'test did not restore the binding')
        require(status()['applied_index'] == cold['applied_index'], 'invalid recovery selected a command')
        with open('/dev/full', 'wb') as full:
            undelivered = run(*unused, success=False, stdout=full)
        receipt = re.search(r'grant (\d+) committed at index (\d+)', undelivered.stderr)
        require(undelivered.returncode == 1 and receipt and receipt[1] == serial and
                'could not deliver' in undelivered.stderr, undelivered.stderr)
        index = int(receipt[2])
        wait_for(lambda: all(journal(i)['committed']['index'] >= index for i in SLOTS),
                 'release did not reach all voters')
        snapshot = [journal(i)['committed'] for i in SLOTS]
        for cmd in (unused, recover):
            confirmation = run(*cmd).stdout
            require(f'grant {serial} committed at index {index}' in confirmation, confirmation)
        require([journal(i)['committed'] for i in SLOTS] == snapshot and not status()['grants'],
                'receipt replay selected another command')
        successor, next_state, next_log = start_holder(stack, 3)
        wait_for(lambda: 'managed block endpoint serving' in next_log.read_text(), 'successor did not serve')
        disk, = ublk() - original_disks
        run_consumer('direct-sweep', disk, '1')
        run_consumer('write-one', next_state / 'sock', '2')
        run_consumer('direct-sweep', disk, '2')
        stop(successor, signal.SIGTERM)
        require(successor.returncode == 0 and ublk() == original_disks and not status()['grants'],
                next_log.read_text())
        print(f'PASS: exact unused grant {serial} returned once at {index}; successor synced and returned')


if __name__ == '__main__':
    main()
