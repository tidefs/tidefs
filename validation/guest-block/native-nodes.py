#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Private native Linux block/ublk handback on real quorum members."""
import argparse
from contextlib import ExitStack
import hashlib
import os
from pathlib import Path
import runpy
import shutil
import sys
import tempfile

HERE = Path(__file__).resolve().parent
FIXTURE = runpy.run_path(str(HERE / 'cluster-nodes.py'))
VOTERS, WRITERS, STAGING = (FIXTURE[k] for k in ('VOTERS', 'WRITERS', 'STAGING'))
require, run = FIXTURE['require'], FIXTURE['run']


def stage(opts, tmp):
    report = FIXTURE['stage'](opts, tmp)
    exe = tmp / 'native-io'
    run('gcc', '-static', '-O2', '-Wall', '-Wextra', '-Werror', HERE / 'native-nodes-io.c', '-o', exe)
    origin = tmp / 'native-origin'
    if opts.origin:
        run('gcc', '-static', '-O2', '-Wall', '-Wextra', '-Werror', HERE / 'native-origin-io.c', '-o', origin)
    hold = tmp / 'native-hold'
    if opts.recall:
        run('gcc', '-static', '-O2', '-Wall', '-Wextra', '-Werror', '-I', opts.mailbox_header.parent,
            HERE / 'native-nodes-hold.c', '-o', hold)
    for key in (1, 3):
        role = tmp / f'native{key}'
        shutil.copytree(tmp / 'role4', role)
        shutil.copyfile(tmp / f'certs/w{key}.key', role / 'cert/writer.key')
        shutil.copyfile(opts.module, role / 'block.ko')
        shutil.copyfile(HERE / 'native-nodes-init', role / 'init')
        shutil.copyfile(exe, role / 'native-io')
        (role / 'native-io').chmod(0o755)
        if opts.origin:
            shutil.copyfile(origin, role / 'native-origin')
            (role / 'native-origin').chmod(0o755)
        if opts.lost_reply and key == 1:
            # Keep voter certificates, leaf pins and consensus addresses.
            # Only the holder's service address uses the cut-test relay.
            deployment = STAGING['volume_deployment'](opts.cli, tmp / 'via-relay', report, tmp / 'certs',
                [f'192.0.2.{i}:19201' for i in VOTERS], [f'192.0.2.254:{19300 + i}' for i in VOTERS], WRITERS)
            for path in deployment.parent.iterdir():
                shutil.copyfile(path, role / path.name)
        if opts.recall:
            shutil.copyfile(hold, role / 'native-hold')
            (role / 'native-hold').chmod(0o755)
        (role / 'role.env').write_text(f'slot=4\nwriter_holder={WRITERS[key - 1]}\n')
        overlay = tmp / f'native{key}.gz'
        STAGING['archive'](role, overlay)
        with (tmp / f'native-boot{key}.gz').open('xb') as out:
            for path in (tmp / 'common.gz', overlay):
                with path.open('rb') as src:
                    shutil.copyfileobj(src, out)
    return report


class Lab(FIXTURE['Lab']):
    def native(self, key, mode):
        label = f'native-{mode}'
        command = self.linux_command(4, mode)
        command[command.index('-initrd') + 1] = self.tmp / f'native-boot{key}.gz'
        self.spawn(label, command)
        return label

    def finish_native(self, vm, marker):
        print(self.wait(vm, marker), flush=True)
        prefix = 'Confirm consumer fencing on stdin: '
        self.send(vm, self.wait(vm, prefix)[len(prefix):])
        print(self.wait(vm, 'cluster native block: writer grant returned at committed index '), flush=True)
        require(self.jobs[vm][0].wait(timeout=45) == 0 and self.wait(vm, 'NATIVE-EXIT ') == 'NATIVE-EXIT 0',
                'native holder VM did not shut down successfully')
        return self.wait(vm, 'NATIVE-BOOT ').split()[-1]

    def start_voters(self):
        for i in VOTERS:
            self.voter(i, 'create')
        boot = {self.booted(i) for i in VOTERS}
        require(len(boot) == 3, 'voters did not boot distinct Linux kernels')
        return boot, self.elected(VOTERS)

    def recall(self):
        self.start_voters()
        vm = self.native(1, 'native-recall')
        print(self.wait(vm, 'NATIVE-STAGED no completion'), flush=True)
        line = self.wait(vm, 'recall confirmed: holder ')
        require(line.startswith(f'recall confirmed: holder {WRITERS[0]} incarnation 1 grant 1 marked at index '),
                'did not obtain the exact authenticated recall')
        print(line, flush=True)
        require(self.wait(vm, 'delegated block device: quorum recall observed') ==
                'delegated block device: quorum recall observed', 'holder did not observe recall')
        self.finish_native(vm, 'NATIVE-RECALLED EIO buffer unchanged')
        print('PASS: native staged read cannot publish after authenticated recall', flush=True)

    def origin(self):
        boots, _ = self.start_voters()
        vm = self.native(1, 'native-origin')
        self.finish_native(vm, 'NATIVE-ORIGIN exact')
        lines = self.lines(vm)
        expected = {'buffered-open', 'buffered-alias-open', 'cleared-O_DIRECT-read',
                    'cleared-O_DIRECT-write', 'cleared-O_DIRECT-sync', 'splice-read', 'splice-write',
                    'fallocate', 'flush-cache-ioctl', 'partition-ioctl', 'inherited-loop', 'dm-open',
                    'write-cache-sysfs'}
        refused = [x.split()[1] for x in lines if x.startswith('DIRECT-QA:refused ')]
        require(len(refused) == len(expected) and set(refused) == expected, 'missing origin refusal')
        for i in VOTERS:
            self.cut(i)
            self.voter(i, 'reopen')
        require(not boots.intersection({self.booted(i) for i in VOTERS}), 'voter boot reused')
        self.elected(VOTERS)
        self.finish_native(self.native(3, 'native-after-origin'), 'NATIVE-ORIGIN-COLD exact')
        print('PASS: native direct origin refusals and exact split I/O survive voter cuts', flush=True)

    def lost_reply(self):
        _, leader = self.start_voters()
        relay = 'reply-relay'
        self.spawn(relay, [sys.executable, HERE / 'cut-write-reply.py', '--await-leader-cut'])
        self.wait(relay, 'RELAY-READY')
        vm = self.native(1, 'native-lose-reply')
        self.wait(vm, 'NATIVE-FIRST-WRITE settled')
        first = self.wait(relay, f'RELAY-WRITE-REPLY 1 {leader} ').split()
        size = int(first[3])
        require(size > 0 and int(first[4]) == 0, 'guard write reply was not delivered')
        self.send(vm, 'LOSE REPLY')
        lost = self.wait(relay, f'RELAY-WRITE-REPLY 2 {leader} ')
        require([int(n) for n in lost.split()[3:]] == [size, size], 'did not hold the full leader reply')
        self.cut(leader)
        self.send(relay, 'LEADER CUT')
        boundary = self.wait(relay, f'RELAY-LOSS-RELEASED {leader}')
        self.finish_native(vm, 'NATIVE-WRITES exact')
        lines = self.lines(relay)
        require([line for line in lines if line.startswith('RELAY-WRITE ')] ==
                [f'RELAY-WRITE {i} {leader}' for i in (1, 2)], 'resubmitted the data write')
        exchanges = {f'RELAY-RECEIPT-EXCHANGE {i}' for i in VOTERS if i != leader}
        require(exchanges.intersection(lines[lines.index(boundary) + 1:]), 'no receipt exchange with a survivor')
        require(not any(line.startswith('RELAY-FAIL ') for line in lines), 'reply relay failed')
        self.voter(leader, 'reopen')
        self.booted(leader)
        self.finish_native(self.native(3, 'native-after-loss'), 'NATIVE-LOST-REPLY exact')
        print('PASS: native leader reply loss reconciled without a second data submission', flush=True)

    def holder_death(self):
        _, leader = self.start_voters()
        vm = self.native(1, 'native-death')
        require(self.wait(vm, 'NATIVE-DEATH-WARM exact') == 'NATIVE-DEATH-WARM exact', 'warm read failed')
        self.send(vm, 'KILL HOLDER')
        print(self.wait(vm, 'NATIVE-OWNER-DIED EIO buffer unchanged'), flush=True)
        require(self.jobs[vm][0].wait(timeout=45) == 0 and self.wait(vm, 'NATIVE-EXIT ') == 'NATIVE-EXIT 0',
                'old holder did not exit after local refusal')
        require(not any('writer grant returned' in line or 'Confirm consumer fencing' in line for line in self.lines(vm)),
                'control close was mistaken for a fence')
        self.cut(leader)
        survivors = [i for i in VOTERS if i != leader]
        self.elected(survivors)
        probe = self.native(3, 'native-busy')
        print(self.wait(probe, 'NATIVE-GRANT-BUSY'), flush=True)
        require(self.jobs[probe][0].wait(timeout=45) == 0 and self.wait(probe, 'NATIVE-EXIT ') == 'NATIVE-EXIT 0',
                'successor did not refuse under the dead holder grant')
        print('PASS: native control death stops I/O and does not return the grant', flush=True)

    def minority(self, operation):
        _, leader = self.start_voters()
        vm = self.native(1, f'native-minority-{operation}')
        require(self.wait(vm, 'NATIVE-WARM exact') == 'NATIVE-WARM exact', 'warm read failed')
        for i in VOTERS:
            if i != leader:
                self.cut(i)
        self.send(vm, 'MINORITY')
        print(self.wait(vm, f'NATIVE-MINORITY {operation} EIO'), flush=True)
        prefix = 'Confirm consumer fencing on stdin: '
        # No fence token is accepted until the blocked descriptor reports a
        # refusal, closes, and the holder has drained the Linux disk.
        if operation == 'read':
            token = self.wait(vm, prefix)[len(prefix):]
            for i in VOTERS:
                if i != leader:
                    self.voter(i, 'reopen')
                    self.booted(i)
            self.send(vm, token)
            print(self.wait(vm, 'cluster native block: writer grant returned at committed index '), flush=True)
            require(self.jobs[vm][0].wait(timeout=45) == 0 and self.wait(vm, 'NATIVE-EXIT ') == 'NATIVE-EXIT 0',
                    'native reader did not return after majority recovered')
        else:
            require(self.jobs[vm][0].wait(timeout=45) == 0 and self.wait(vm, 'NATIVE-EXIT ') == 'NATIVE-EXIT 0',
                    'native minority write did not retain the unresolved grant')
            lines = self.lines(vm)
            require(not any(line.startswith(prefix) or 'writer grant returned' in line for line in lines),
                    'unknown write improperly discharged its pin')
            for i in VOTERS:
                if i != leader:
                    self.voter(i, 'reopen')
                    self.booted(i)
            probe = self.native(3, 'native-busy')
            print(self.wait(probe, 'NATIVE-GRANT-BUSY'), flush=True)
            require(self.jobs[probe][0].wait(timeout=45) == 0 and self.wait(probe, 'NATIVE-EXIT ') == 'NATIVE-EXIT 0',
                    'successor did not refuse under the exact unresolved grant')
        print(f'PASS: native minority {operation}', flush=True)

    def handback(self):
        boot, _ = self.start_voters()
        first = self.finish_native(self.native(1, 'native-write'), 'NATIVE-WRITES exact')
        for i in VOTERS:
            self.cut(i)
            self.voter(i, 'reopen')
        fresh = {self.booted(i) for i in VOTERS}
        require(len(fresh) == 3 and not boot.intersection(fresh) and first not in boot | fresh,
                'not separate holder and fresh voter boots')
        self.elected(VOTERS)
        host = self.spawn('host-ublk', self.linux_command(4, 'host-ublk'))
        for marker in ('read both guest blocks and hole', 'direct third write and fsync completed',
                       'detached after committed return'):
            print(self.wait('host-ublk', 'cluster ublk: ' + marker), flush=True)
        require(host.wait(timeout=45) == 0 and self.wait('host-ublk', 'cluster ublk: exit=') == 'cluster ublk: exit=0',
                'ublk host did not shut down successfully')
        last = self.finish_native(self.native(3, 'native-read'), 'NATIVE-HANDBACK exact')
        require(last not in boot | fresh | {first, self.wait('host-ublk', 'UBLK-BOOT ').split()[-1]},
                'reuse of holder kernel across handback')
        print('PASS: native -> voter cut and reopen -> ublk -> native', flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'voter_kernel', 'busybox', 'module', 'logs'):
        p.add_argument(arg, type=lambda s: Path(s).resolve())
    choice = p.add_mutually_exclusive_group()
    choice.add_argument('--minority', choices=('read', 'write'))
    choice.add_argument('--recall', action='store_true')
    choice.add_argument('--holder-death', action='store_true')
    choice.add_argument('--lost-reply', action='store_true')
    choice.add_argument('--origin', action='store_true')
    p.add_argument('--mailbox-header', type=lambda s: Path(s).resolve())
    opts = p.parse_args()
    if opts.recall and (not opts.mailbox_header or opts.mailbox_header.name != 'cluster_mailbox.h'):
        p.error('--recall requires the exact --mailbox-header')
    opts.host_ublk = True
    os.umask(0o077)
    require(',' not in str(opts.logs), 'image paths cannot contain comma')
    require(shutil.disk_usage(opts.logs.parent).free > (2048 << 20), 'insufficient image space')
    FIXTURE['network'](True)
    opts.logs.mkdir()
    with (opts.logs / 'inputs.sha256').open('x') as out:
        for file in (opts.cli, opts.voter_kernel, opts.busybox, opts.module, Path(__file__),
                     HERE / 'native-nodes-init', HERE / 'native-nodes-io.c'):
            with file.open('rb') as f:
                print(hashlib.file_digest(f, 'sha256').hexdigest(), file.name, file=out)
        if opts.origin:
            with (HERE / 'native-origin-io.c').open('rb') as f:
                print(hashlib.file_digest(f, 'sha256').hexdigest(), 'native-origin-io.c', file=out)
        if opts.recall:
            for file in (opts.mailbox_header, HERE / 'native-nodes-hold.c'):
                with file.open('rb') as f:
                    print(hashlib.file_digest(f, 'sha256').hexdigest(), file.name, file=out)
    with tempfile.TemporaryDirectory(prefix='native-node-', dir=opts.logs.parent) as tmp, ExitStack() as stack:
        tmp = Path(tmp)
        lab = Lab(opts, tmp, stack, stage(opts, tmp))
        if opts.recall:
            lab.recall()
        elif opts.origin:
            lab.origin()
        elif opts.lost_reply:
            lab.lost_reply()
        elif opts.holder_death:
            lab.holder_death()
        elif opts.minority:
            lab.minority(opts.minority)
        else:
            lab.handback()


if __name__ == '__main__':
    main()
