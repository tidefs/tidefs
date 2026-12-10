#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the installed clustered vhost-user-blk path against three Linux kernels."""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import signal
import subprocess as sp
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
STAGING = runpy.run_path(str(HERE.parent / 'clustered-ublk-cut/run.py'))
RUNTIME = runpy.run_path(str(HERE.parent / 'power-cut/run.py'))['elf_runtime_paths']
BYTES = 64 << 20
VOTERS = (1, 2, 3)
WRITERS = [f'{n:02x}' * 16 for n in (71, 72, 73, 74)]


def require(pred, msg):
    if not pred:
        raise RuntimeError(msg)


def run(*args, **kw):
    return sp.run(args, check=True, **kw)


def links():
    return {link['ifname'] for link in json.loads(sp.check_output(['ip', '-j', 'link', 'show']))}


def network(host_ublk):
    require(os.geteuid() == 0 and links() == {'lo'}, 'require root in a fresh private network namespace')
    require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
            'require a private mount namespace')
    require(Path('/run/tidefs/import').is_dir(), 'need /run/tidefs/import mountpoint')
    run('mount', '--make-rprivate', '/')
    run('mount', '-t', 'tmpfs', '-o', 'mode=0700', 'tmpfs', '/run/tidefs/import')
    run('ip', 'link', 'set', 'lo', 'up')
    run('ip', 'link', 'add', 'nodebr', 'type', 'bridge')
    run('ip', 'address', 'add', '192.0.2.254/24', 'dev', 'nodebr')
    run('ip', 'link', 'set', 'nodebr', 'up')
    deployment = STAGING['volume_deployment'](report, Path('/cert'),
        [f'192.0.2.{i}:19201' for i in VOTERS], [f'192.0.2.{i}:19202' for i in VOTERS], WRITERS)
    for i in (*VOTERS, 4) if host_ublk else VOTERS:
        run('ip', 'tuntap', 'add', 'dev', f'nodetap{i}', 'mode', 'tap')
        run('ip', 'link', 'set', f'nodetap{i}', 'master', 'nodebr')
        run('ip', 'link', 'set', f'nodetap{i}', 'up')


def stage(opts, tmp):
    seed = tmp / 'seed'
    with seed.open('xb') as f:
        f.truncate(128 << 20)
    target = 'guestseed/test'
    run(opts.cli, 'pool', 'create', 'guestseed', '--no-mount', '--file-devices', '--devices', seed)
    run(opts.cli, 'volume', 'create', target, '--size', str(BYTES), '--devices', seed)
    report = json.loads(sp.check_output([opts.cli, 'cluster', 'volume-seed', target, '--devices', seed]))
    require(report['volume_bytes'] == BYTES, 'wrong seeded volume size')
    certs = tmp / 'certs'
    certs.mkdir()
    STAGING['certificates'](certs)
    base = tmp / 'base'
    for d in ('bin', 'dev', 'proc', 'sys', 'run', 'state'):
        (base / d).mkdir(parents=True)
    for src, dst in ((opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'), (HERE / 'voter-init', 'init')):
        shutil.copyfile(src, base / dst)
        (base / dst).chmod(0o755)
    for name in ('sh', 'mount', 'grep', 'cat', 'ip', 'poweroff', 'mkdir', 'chmod'):
        (base / 'bin' / name).symlink_to('busybox')
    for path in RUNTIME(opts.cli):
        dst = base / path.relative_to('/')
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, dst)
        dst.chmod(0o755)
    common = tmp / 'common.gz'
    STAGING['archive'](base, common)
    for i in (*VOTERS, 4) if opts.host_ublk else VOTERS:
        role = tmp / f'role{i}'
        keys = role / 'cert'
        keys.mkdir(parents=True)
        public = ['ca.der'] + [f'{r}{j}.der' for r in 'vs' for j in VOTERS]
        public += [f'w{j}.der' for j in range(1, len(WRITERS) + 1)]
        for name in public:
            shutil.copyfile(certs / name, keys / name)
        if i in VOTERS:
            (role / 'deployment.toml').write_text(deployment)
            for name, dst in ((f'v{i}.key', 'peer.key'), (f's{i}.key', 'service.key')):
                shutil.copyfile(certs / name, keys / dst)
        else:
            shutil.copyfile(HERE / 'ublk-init', role / 'init')
            (role / 'init').chmod(0o755)
            shutil.copyfile(certs / 'w2.key', keys / 'writer.key')
            cfg = writer_config(report, 2, Path('/cert'), Path('/state/private'),
                                Path('/state/private/block.sock'), Path('/cert/writer.key'))
            (role / 'writer.json').write_text(json.dumps(cfg))
        (role / 'role.env').write_text(f'slot={i}\npool={report["pool_id"]}\ndataset={report["dataset_id"]}\n')
        overlay = tmp / f'role{i}.gz'
        STAGING['archive'](role, overlay)
        with (tmp / f'boot{i}.gz').open('xb') as out:
            for path in (common, overlay):
                with path.open('rb') as src:
                    shutil.copyfileobj(src, out)
        if i not in VOTERS:
            continue
        with (tmp / f'journal{i}').open('xb') as f:
            f.truncate(384 << 20)
        run('mkfs.ext4', '-q', '-F', tmp / f'journal{i}')
        run('cp', '--sparse=always', seed, tmp / f'member{i}')
    return report


def writer_config(report, n, certs, home, sock, key, *, via_relay=False):
    def address(i):
        return f'192.0.2.254:{19300 + i}' if via_relay else f'192.0.2.{i}:19202'

    return dict(genesis=report['root'], volume_bytes=BYTES, ca=str(certs / 'ca.der'),
                peers=[dict(address=address(i), name=f's{i}', incarnation=1,
                            certificate=str(certs / f's{i}.der')) for i in VOTERS],
                writer_id=WRITERS[n-1], writer_incarnation=1,
                writer_certificate=str(certs / f'w{n}.der'), writer_key=str(key),
                state_dir=str(home), socket=str(sock))


class Lab:
    def __init__(self, opts, tmp, stack, report):
        self.opts, self.tmp, self.stack, self.report = opts, tmp, stack, report
        self.jobs, self.nodes = {}, {}

    @staticmethod
    def stop(p):
        if p.poll() is None:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        p.wait(timeout=10)
        p.stdin.close()

    def spawn(self, name, argv):
        log = self.opts.logs / (name + '.log')
        with log.open('xb') as f:
            p = sp.Popen(argv, stdin=sp.PIPE, stdout=f, stderr=sp.STDOUT, start_new_session=True)
        self.stack.callback(self.stop, p)
        self.jobs[name] = p, log
        return p

    def lines(self, name):
        log = self.jobs[name][1].read_bytes()
        # Serial output is written a few bytes at a time. Never accept a
        # half-printed marker or treat a bare CR as a finished line.
        return log.rpartition(b'\n')[0].decode(errors='replace').splitlines()

    def wait(self, name, prefix, seconds=60):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            for line in self.lines(name):
                if line.startswith(prefix):
                    return line
            if self.jobs[name][0].poll() is not None:
                break
            time.sleep(.025)
        raise RuntimeError(f'{name}: missing {prefix!r}; inspect its log')

    def send(self, name, value):
        stream = self.jobs[name][0].stdin
        stream.write((value + '\n').encode())
        stream.flush()

    def linux_command(self, slot, mode):
        opts, tmp = self.opts, self.tmp
        argv = ['qemu-system-x86_64', '-nodefaults', '-no-user-config', '-no-reboot',
                '-machine', 'q35,accel=kvm', '-cpu', 'host', '-m', '640M', '-smp', '2',
                '-display', 'none', '-monitor', 'none', '-serial', 'stdio',
                '-kernel', opts.voter_kernel, '-initrd', tmp / f'boot{slot}.gz',
                '-append', f'console=ttyS0 rdinit=/init panic=-1 loglevel=3 tidefs_node={mode}',
                '-netdev', f'tap,id=lan,ifname=nodetap{slot},script=no,downscript=no',
                '-device', f'virtio-net-pci,netdev=lan,mac=02:00:00:00:0c:{slot:02x}']
        return argv

    def voter(self, slot, mode, suffix=''):
        name = f'voter{slot}-{mode}{suffix}'
        argv = self.linux_command(slot, mode)
        tmp = self.tmp
        for disk in ('journal', 'member'):
            argv += ['-drive', f'if=none,id={disk},file={tmp / (disk + str(slot))},format=raw,cache=none',
                     '-device', f'virtio-blk-pci,drive={disk},serial=tidefs-node-{disk}']
        self.nodes[slot] = name
        self.spawn(name, argv)

    def booted(self, slot):
        name = self.nodes[slot]
        boot_id = self.wait(name, f'NODE-BOOT {slot} ').split()[-1]
        require(re.fullmatch(r'[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}', boot_id),
                f'{name}: invalid Linux boot id')
        self.wait(name, f'cluster voter {slot}: holder service on')
        return boot_id

    def cut(self, slot):
        name = self.nodes[slot]
        p, log = self.jobs[name]
        require(p.poll() is None, f'{name} died before scheduled cut')
        p.kill()
        require(p.wait(timeout=10) == -signal.SIGKILL, f'{name}: QEMU did not stop')
        with log.open('ab') as out:
            out.write(b'\nHOST: SIGKILL QEMU\n')

    def elected(self, slots):
        deadline = time.monotonic() + 50
        while time.monotonic() < deadline:
            hits = [i for i in slots if f'cluster voter {i}: confirmed a fresh majority'
                    in self.lines(self.nodes[i]) and self.jobs[self.nodes[i]][0].poll() is None]
            if hits:
                require(len(hits) == 1, 'ambiguous leader evidence')
                return hits[0]
            time.sleep(.05)
        raise RuntimeError('no voter confirmed a fresh majority')

    def holder(self, n, *, via_relay=False):
        home = self.tmp / f'h{n}'
        home.mkdir()
        sock, certs = home / 's', self.tmp / 'certs'
        cfg = writer_config(self.report, n, certs, home, sock, certs / f'w{n}.key', via_relay=via_relay)
        p = home / 'config.json'
        p.write_text(json.dumps(cfg))
        target = self.report['pool_id'] + '/' + self.report['dataset_id']
        name = f'holder{n}'
        self.spawn(name, [self.opts.cli, 'block', 'cluster-guest', target, '--quorum-config', p])
        return name, sock

    def guest(self, n, mode, *, via_relay=False):
        owner, sock = self.holder(n, via_relay=via_relay)
        self.wait(owner, 'cluster guest block: writer serving; voter=')
        deadline = time.monotonic() + 10
        while not sock.is_socket() and self.jobs[owner][0].poll() is None and time.monotonic() < deadline:
            time.sleep(.025)
        require(sock.is_socket(), 'no bound guest socket')
        vm = f'guest{n}'
        self.spawn(vm, [HERE / 'run-vmm.sh', self.opts.guest_kernel, self.opts.initrd, sock,
                        f'tidefs_probe={mode}'])
        return vm, owner, sock

    def guest_exit(self, vm):
        require(self.jobs[vm][0].wait(timeout=45) == 0, 'VMM did not exit cleanly')
        require(self.wait(vm, 'guest-block probe exit=') == 'guest-block probe exit=0', 'guest probe failed')

    def return_grant(self, vm, owner, sock):
        self.guest_exit(vm)
        marker = 'Confirm consumer fencing on stdin: '
        token = self.wait(owner, marker)[len(marker):]
        require(not sock.exists(), 'old socket still present after drain')
        self.send(owner, token)
        require(self.jobs[owner][0].wait(timeout=45) == 0, 'grant was not returned')
        print(self.wait(owner, 'cluster guest block: writer grant returned at committed index'), flush=True)

    def history(self):
        for i in VOTERS:
            self.voter(i, 'create')
        boot = {i: self.booted(i) for i in VOTERS}
        require(len(set(boot.values())) == 3, 'voters did not boot distinct Linux kernels')
        leader = self.elected(VOTERS)
        if self.opts.receipt_cut:
            self.receipt_history(leader, boot)
            return
        vm, owner, sock = self.guest(1, 'cluster-write')
        print(self.wait(vm, 'cluster guest: first write and flush completed'), flush=True)
        self.cut(leader)
        print(f'voter {leader}: killed QEMU ({boot[leader]})', flush=True)
        self.send(vm, 'VOTER STOPPED')
        print(self.wait(vm, 'cluster guest: second write and flush completed'), flush=True)
        print(self.wait(vm, 'cluster guest: driver rebind verified'), flush=True)
        self.return_grant(vm, owner, sock)
        survivors = [i for i in VOTERS if i != leader]
        new_leader = self.elected(survivors)
        self.voter(leader, 'reopen')
        reopened = self.booted(leader)
        require(reopened not in boot.values(), 'reopened voter did not boot a fresh kernel')
        boot[leader] = reopened
        vm, owner, sock = self.guest(2, 'cluster-reopen')
        print(self.wait(vm, 'cluster guest: fresh attachment verified'), flush=True)
        self.return_grant(vm, owner, sock)
        vm, owner, sock = self.guest(3, 'cluster-minority')
        self.wait(vm, 'cluster guest: armed minority write')
        # Each affected TAP is a single private voter cable. The holder
        # keeps a live network path to the remaining voter, not zero routes.
        isolated = [i for i in VOTERS if i != new_leader]
        for i in isolated:
            require(self.jobs[self.nodes[i]][0].poll() is None, 'voter dead before partition')
            run('ip', 'link', 'set', f'nodetap{i}', 'down')
        ports = {p['ifname']: p['flags'] for p in json.loads(sp.check_output(['ip', '-j', 'link', 'show']))}
        require('UP' in ports[f'nodetap{new_leader}'] and all('UP' not in ports[f'nodetap{i}'] for i in isolated),
                'private bridge does not have exactly one running voter port')
        print(f'voter {new_leader}: only reachable voter before direct write', flush=True)
        self.send(vm, 'MINORITY ONLY')
        print(self.wait(vm, 'cluster guest: minority write returned EIO'), flush=True)
        self.guest_exit(vm)
        require(self.jobs[owner][0].wait(timeout=20) == 1, 'faulted writer did not fail closed')
        self.wait(owner, 'tidefsctl block cluster-guest: unsettled or failed block write')
        require(not sock.exists(), 'faulted writer left a socket')
        # A transport error during a new election cannot establish grant
        # retention. Boot all voters on their unchanged journals and members,
        # then require an authenticated reply from a confirmed majority.
        for i in VOTERS:
            self.cut(i)
        for i in isolated:
            run('ip', 'link', 'set', f'nodetap{i}', 'up')
        for i in VOTERS:
            self.voter(i, 'reopen', '-after-minority')
        healed = {self.booted(i) for i in VOTERS}
        require(len(healed) == 3 and not healed.intersection(boot.values()), 'not three fresh voter boots')
        self.elected(VOTERS)
        successor, refused = self.holder(4)
        self.wait(successor, 'tidefsctl block cluster-guest: writer grant busy; no device attached')
        require(self.jobs[successor][0].wait(timeout=10) == 1 and not refused.exists(),
                'faulted grant exposed another socket')
        print('cluster guest: healed majority retained faulted grant', flush=True)


    def receipt_history(self, leader, boot):
        relay = 'reply-relay'
        command = [sys.executable, HERE / 'cut-write-reply.py']
        if self.opts.cut_receipt_leader:
            command.append('--await-leader-cut')
        self.spawn(relay, command)
        if not self.opts.cut_receipt_leader:
            self.jobs[relay][0].stdin.close()
        self.wait(relay, 'RELAY-READY')
        vm, owner, sock = self.guest(1, 'cluster-receipt', via_relay=True)
        print(self.wait(vm, 'cluster guest: first write and flush completed'), flush=True)
        require(self.wait(relay, 'RELAY-WRITE ') == f'RELAY-WRITE 1 {leader}',
                'first settled write did not go to the observed leader')
        first = self.wait(relay, f'RELAY-WRITE-REPLY 1 {leader} ').split()
        size = int(first[3])
        require(size > 0 and int(first[4]) == 0, 'guard write reply was not delivered')
        self.send(vm, 'LOSE REPLY')
        lost = self.wait(relay, f'RELAY-WRITE-REPLY 2 {leader} ')
        require([int(n) for n in lost.split()[3:]] == [size, size],
                'did not withhold the full leader reply (compared to the guard write)')
        boundary = lost
        if self.opts.cut_receipt_leader:
            self.cut(leader)
            print(f'voter {leader}: killed QEMU before releasing the lost reply', flush=True)
            self.send(relay, 'LEADER CUT')
            boundary = self.wait(relay, f'RELAY-LOSS-RELEASED {leader}')
        print(self.wait(vm, 'cluster guest: second write and flush completed'), flush=True)
        self.return_grant(vm, owner, sock)
        lines = self.lines(relay)
        writes = [line for line in lines if line.startswith('RELAY-WRITE ')]
        queries = [i for i, line in enumerate(lines) if line.startswith('RELAY-RECEIPT-QUERY ')]
        require(writes == [f'RELAY-WRITE {i} {leader}' for i in (1, 2)], 'unexpected write submission')
        require(queries and lines.index(boundary) < queries[0], 'receipt lookup did not follow reply loss')
        if self.opts.cut_receipt_leader:
            # The original route may still be tried: TCP can accept an upload
            # locally while its remote VM is gone. Require a completed TLS
            # exchange with a survivor, not absence of retry attempts.
            exchanges = {f'RELAY-RECEIPT-EXCHANGE {i}' for i in VOTERS if i != leader}
            require(exchanges.intersection(lines[lines.index(boundary) + 1:]),
                    'no receipt exchange with a surviving voter')
            self.elected([i for i in VOTERS if i != leader])
        require(not any(line.startswith('RELAY-FAIL ') for line in lines), 'reply relay failed')
        print(f'withheld {size} reply bytes from voter {leader}; two data submissions and a receipt lookup',
              flush=True)
        for i in VOTERS:
            if i != leader or not self.opts.cut_receipt_leader:
                self.cut(i)
        for i in VOTERS:
            self.voter(i, 'reopen')
        new = {self.booted(i) for i in VOTERS}
        require(len(new) == 3 and not new.intersection(boot.values()), 'not three fresh voter boots')
        self.elected(VOTERS)
        if self.opts.host_ublk:
            vm = 'host-ublk'
            host = self.spawn(vm, self.linux_command(4, 'host-ublk'))
            boot_id = self.wait(vm, 'UBLK-BOOT ').split()[-1]
            require(re.fullmatch(r'[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}', boot_id)
                    and boot_id not in new and boot_id not in boot.values(), 'invalid or reused host boot id')
            for marker in ('read both guest blocks and hole', 'direct third write and fsync completed',
                           'detached after committed return'):
                print(self.wait(vm, 'cluster ublk: ' + marker), flush=True)
            require(host.wait(timeout=45) == 0 and self.wait(vm, 'cluster ublk: exit=') == 'cluster ublk: exit=0',
                    'ublk host did not shut down successfully')
            vm, owner, sock = self.guest(3, 'cluster-after-ublk')
            print(self.wait(vm, 'cluster guest: verified ublk block'), flush=True)
        else:
            vm, owner, sock = self.guest(2, 'cluster-reopen')
            print(self.wait(vm, 'cluster guest: fresh attachment verified'), flush=True)
        self.return_grant(vm, owner, sock)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--receipt-cut', action='store_true', help='drop the second write reply and recover its receipt')
    p.add_argument('--cut-receipt-leader', action='store_true',
                   help='kill the leader before allowing loss of its withheld reply')
    p.add_argument('--host-ublk', action='store_true', help='hand off to a Linux host with built-in ublk')
    for arg in ('cli', 'voter_kernel', 'busybox', 'guest_kernel', 'initrd', 'logs'):
        p.add_argument(arg, type=lambda s: Path(s).resolve())
    opts = p.parse_args()
    os.umask(0o077)
    require(',' not in str(opts.logs), 'image paths cannot contain comma')
    require(shutil.disk_usage(opts.logs.parent).free > (2048 << 20), 'insufficient image space')
    if (opts.host_ublk or opts.cut_receipt_leader) and not opts.receipt_cut:
        p.error('--host-ublk and --cut-receipt-leader require --receipt-cut')
    network(opts.host_ublk)
    opts.logs.mkdir()
    with (opts.logs / 'inputs.sha256').open('x') as out:
        for file in (opts.cli, opts.voter_kernel, opts.busybox, opts.guest_kernel, opts.initrd):
            with file.open('rb') as f:
                print(hashlib.file_digest(f, 'sha256').hexdigest(), file.name, file=out)
    with tempfile.TemporaryDirectory(prefix='node-', dir=opts.logs.parent) as tmp, ExitStack() as stack:
        tmp = Path(tmp)
        Lab(opts, tmp, stack, stage(opts, tmp)).history()


if __name__ == '__main__':
    main()
