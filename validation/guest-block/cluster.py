#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the installed vhost-user-blk writer and three real CLI voters."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import socket
import subprocess as sp
import tempfile
import time

HERE = Path(__file__).resolve().parent
STAGING = runpy.run_path(str(HERE.parent / 'clustered-ublk-cut/run.py'))
BYTES = 64 << 20
WRITERS = [f'{n:02x}' * 16 for n in (71, 72, 73)]


def require(value, message):
    if not value:
        raise RuntimeError(message)


def run(opts, base):
    require(shutil.disk_usage(base).free > (600 << 20), 'insufficient disposable media space')
    certs = base / 'certs'
    certs.mkdir()
    STAGING['certificates'](certs)
    seed = base / 'seed'
    with seed.open('xb') as f:
        f.truncate(128 << 20)
    cli = opts.cli
    target = 'guestseed/test'
    sp.run([cli, 'pool', 'create', 'guestseed', '--no-mount', '--file-devices', '--devices', seed], check=True)
    sp.run([cli, 'volume', 'create', target, '--size', str(BYTES), '--devices', seed], check=True)
    report = json.loads(sp.check_output([cli, 'cluster', 'volume-seed', target, '--devices', seed]))
    require(report['volume_bytes'] == BYTES, 'wrong seeded volume size')
    with ExitStack() as stack:
        six = [stack.enter_context(socket.socket()) for _ in range(6)]
        for s in six:
            s.bind(('127.0.0.1', 0))
        addrs = [f'127.0.0.1:{s.getsockname()[1]}' for s in six]
    peers = range(1, 4)
    deployment = STAGING['volume_deployment'](cli, base / 'deployment', report, certs,
                                               addrs[:3], addrs[3:], WRITERS if opts.socket_refusal else WRITERS[:2])
    processes = []

    def start(name, argv):
        log = opts.logs / (name + '.log')
        with log.open('xb') as f:
            p = sp.Popen(argv, stdin=sp.PIPE, stdout=f, stderr=sp.STDOUT, start_new_session=True)
        processes.append(p)
        return p, log

    def lines(job):
        return job[1].read_text(errors='replace').splitlines()

    def wait(job, prefix, seconds=45):
        until = time.monotonic() + seconds
        while time.monotonic() < until:
            match = next((line for line in lines(job) if line.startswith(prefix)), None)
            if match is not None:
                return match
            if job[0].poll() is not None:
                break
            time.sleep(.025)
        raise RuntimeError(f'{job[1]}: expected {prefix!r}')

    def send(job, msg):
        job[0].stdin.write((msg + '\n').encode())
        job[0].stdin.flush()

    def voter(i, create=True):
        home = base / f'v{i}'
        disk = home / 'pool'
        if create:
            home.mkdir()
            sp.run(['cp', '--sparse=always', seed, disk], check=True)
        name = f'voter{i}' if create else f'voter{i}-cold'
        return start(name, ['unshare', '--mount', '--propagation', 'private',
            'sh', '-ec', 'mount -t tmpfs -o mode=0700 tmpfs /run/tidefs/import; exec "$@"',
            'voter', cli, 'cluster', 'volume-voter', *(['--create'] if create else []), '--slot', str(i),
            '--deployment', deployment, '--state-dir', home / 'state', '--devices', disk,
            '--private-key', certs / f'v{i}.key', '--holder-service-key', certs / f's{i}.key'])

    def holder(n, socket_name='s'):
        home = base / f'h{n}'
        home.mkdir()
        sock = home / socket_name
        return start(f'holder{n}', [cli, 'block', 'cluster-guest', '--deployment', deployment,
            '--holder', WRITERS[n-1], '--private-key', certs / f'w{n}.key',
            '--state-dir', home, '--socket', sock]), sock

    def grant_status(n):
        report = json.loads(sp.check_output([cli, 'cluster', 'volume-status', '--deployment', deployment,
            '--holder', WRITERS[n-1], '--private-key', certs / f'w{n}.key', '--json']))
        require(report['status'] == 'confirmed' and report['source'] == 'quorum',
                f'no authoritative grant view: {report}')
        return report

    def wait_ready(voters):
        for i, job in voters.items():
            wait(job, f'cluster voter {i}: holder service on')
        until = time.monotonic() + 30
        while time.monotonic() < until:
            elected = [i for i, j in voters.items() if f'cluster voter {i}: confirmed a fresh majority' in lines(j)]
            if elected:
                require(len(elected) == 1, 'did not observe exactly one ready leader')
                return elected[0]
            time.sleep(.025)
        raise RuntimeError('did not observe a ready block leader')

    def card_roundtrip(voters, elected):
        uid, gid = (int(os.environ[name]) for name in ('SUDO_UID', 'SUDO_GID'))
        before = grant_status(1)
        require(not before['grants'], 'volume is not initially available')
        with tempfile.TemporaryDirectory(prefix='tidefs-volume-card.') as directory:
            path = Path(directory)
            relay = None
            if opts.litex_card_cut_write:
                relay = start('reply-relay', ['python3', HERE / 'cut-write-reply.py', '--await-leader-cut',
                                            '--loopback', *(addr.split(':')[1] for addr in addrs[3:])])
                ports = wait(relay, 'RELAY-READY ').split()[1:]
                require(len(set(ports)) == 3, 'expected three distinct relay listeners')
                # Only routes change; keep the exact enrolled service leaves.
                holder_deployment = STAGING['volume_deployment'](cli, path / 'deployment', report, certs,
                    addrs[:3], [f'127.0.0.1:{port}' for port in ports], WRITERS[:2])
            else:
                shutil.copytree(deployment.parent, path / 'deployment')
                holder_deployment = path / 'deployment' / deployment.name
            holder_args = []
            for n in (1, 2):
                state, key = path / f'state{n}', path / f'writer{n}.key'
                state.mkdir(mode=0o700)
                shutil.copyfile(certs / f'w{n}.key', key)
                holder_args.append(['--deployment', str(holder_deployment),
                                    '--holder', WRITERS[n-1], '--private-key', str(key), '--state-dir', str(state)])
            spec = path / 'selection.json'
            spec.write_text(json.dumps(dict(pool=report['pool_id'], dataset=report['dataset_id'],
                                            filesystem=(json.loads(opts.litex_card_file.read_bytes())
                                                        if opts.litex_card_file else None),
                                            lost_commit=opts.litex_card_lost_commit,
                                            lost_return=opts.litex_card_lost_return,
                                            open_ports=opts.litex_card_packet,
                                            failover=opts.litex_card_failover,
                                            cut_write=opts.litex_card_cut_write,
                                            guest_loss=opts.litex_card_guest_loss,
                                            roster_seal=before['roster_seal'], holder_args=holder_args)))
            for entry in path.rglob('*'):
                os.chown(entry, uid, gid)
            os.chown(path, uid, gid)
            caps = (['--bounding-set=-all,+net_raw', '--inh-caps=-all,+net_raw', '--ambient-caps=-all,+net_raw']
                    if opts.litex_card_packet else [])
            check = HERE.parents[1] / 'gateware/frame/linux/check.sh'
            workload = (['python3', '-EsB', check.with_name('check_provision.py'), '--quorum-preboot',
                         spec, opts.litex_card] if opts.litex_card_preboot else
                        [check, '--quorum-block', spec, '--wide-ddr', '--profile', opts.litex_card,
                         opts.kernel, 'builtin'])
            guest = start('litex-card', ['unshare', '--mount', '--propagation', 'private', '--pid', '--fork',
                '--kill-child', '--mount-proc', '--', 'setpriv', f'--reuid={uid}', f'--regid={gid}',
                '--init-groups', '--no-new-privs', *caps, *workload])
            if opts.litex_card_failover:
                wait(guest, 'QUORUM: block synced before cut', seconds=330)
                live = grant_status(1)
                grants = live['grants']
                require(len(grants) == 1 and grants[0]['holder'] == WRITERS[0] and grants[0]['mode'] == 'write',
                        'block writer was not active at the cut')
                # Only one block voter remains while the guest syncs the file.
                offline = next(i for i in voters if i != elected)
                for i in (elected, offline):
                    voter_process, _ = voters[i]
                    require(voter_process.poll() is None, 'voter stopped before its scheduled cut')
                    voter_process.kill()
                    require(voter_process.wait(timeout=5) == -signal.SIGKILL, 'block voter did not stop')
                print(f'cluster LiteX block: stopped leader {elected} and voter {offline}, leaving one voter',
                      flush=True)
                send(guest, 'go')
                wait(guest, 'QUORUM: file synced during outage', seconds=90)
                require(all(voters[i][0].poll() == -signal.SIGKILL for i in (elected, offline)),
                        'file did not sync during the block outage')
                print('cluster LiteX block: file synced before block majority was restored', flush=True)
                voters[offline] = voter(offline, create=False)
                new_leader = wait_ready({i: job for i, job in voters.items() if i != elected})
                restored = grant_status(1)
                require(restored['grants'] == grants and restored['applied_index'] > live['applied_index'],
                        'new majority did not retain the exact block writer')
                print(f'cluster LiteX block: new leader {new_leader} confirmed the original writer', flush=True)
                send(guest, 'go')
            if relay is not None:
                journal_commands = runpy.run_path(str(HERE.parent / 'quorum_journal.py'))['journal_commands']
                busybox = Path(shutil.which('busybox'))
                with busybox.open('rb') as binary:
                    blocks = [binary.read(4096), binary.read(4096)]
                require(all(len(b) == 4096 for b in blocks) and blocks[0] != blocks[1], 'expected two distinct blocks')

                def writes_on(slot):
                    return [(index, payload) for _, index, payload in
                            journal_commands(base / f'v{slot}/state', committed_only=True)
                            if payload.startswith(b'TWRT\x02\0\0\0')]

                reply = wait(relay, f'RELAY-WRITE-REPLY 1 {elected} ', seconds=330)
                size, dropped = map(int, reply.split()[3:])
                require(size > 0 and dropped == 0, 'guard write reply was not delivered')
                lost = wait(relay, f'RELAY-WRITE-REPLY 2 {elected} ', seconds=30)
                require(list(map(int, lost.split()[3:])) == [size, size], 'second full reply was not withheld')
                original_writes = writes_on(elected)
                require([(row[40:56], int.from_bytes(row[144:152], 'little'), row[152:])
                         for _, row in original_writes] ==
                        [(bytes.fromhex(WRITERS[0]), offset, data) for offset, data in zip((4096, 12288), blocks)],
                        'leader did not record both exact writes before the cut')
                leader, _ = voters[elected]
                leader.kill()
                require(leader.wait(timeout=1) == -signal.SIGKILL, 'block leader did not stop')
                send(relay, 'LEADER CUT')
                boundary = wait(relay, f'RELAY-LOSS-RELEASED {elected}')
                successor = wait_ready({i: job for i, job in voters.items() if i != elected})
            # The ext4 recovery cases have two guest runs, each with its own
            # 600 s deadline, plus model compilation, admission and drain.
            slow_recovery = opts.litex_card_guest_loss or (opts.litex_card_file and opts.litex_card_lost_return)
            timeout = 1800 if slow_recovery else 900
            require(guest[0].wait(timeout=timeout) == 0, f'LiteX card failed: {guest[1]}')
            if relay is not None:
                traffic = lines(relay)
                writes = [line for line in traffic if line.startswith('RELAY-WRITE ')]
                exchanges = {f'RELAY-RECEIPT-EXCHANGE {i}' for i in peers if i != elected}
                require(writes == [f'RELAY-WRITE {n} {elected}' for n in (1, 2)] and
                        exchanges.intersection(traffic[traffic.index(boundary) + 1:]) and
                        not any(line.startswith('RELAY-FAIL ') for line in traffic),
                        'expected two writes and a receipt exchange with a surviving voter after the cut')
                require(writes_on(successor) == original_writes, 'elected successor changed the committed writes')
                print(f'cluster LiteX block: lost {size} reply bytes on leader {elected}; '
                      'two submissions and a receipt exchange with a surviving voter', flush=True)
        if opts.litex_card_lost_commit:
            old = grant_status(2)
            require(old['applied_index'] > before['applied_index'] and len(old['grants']) == 1
                    and old['grants'][0]['holder'] == WRITERS[0] and old['grants'][0]['mode'] == 'write',
                    f'ambiguous block completion did not retain the old writer: {old}')
            for child, _ in voters.values():
                child.kill()
                require(child.wait(timeout=10) == -signal.SIGKILL, 'voter did not stop')
            wait_ready({i: voter(i, create=False) for i in peers})
            recovered = grant_status(2)
            require(recovered['grants'] == old['grants'] and recovered['applied_index'] >= old['applied_index'],
                    'cold quorum lost the exact unresolved grant')
            successor, sock = holder(2)
            require(successor[0].wait(timeout=24) == 1 and not sock.exists(), 'unfenced grant exposed another socket')
            wait(successor, 'tidefsctl block cluster-guest: writer grant busy; no device attached')
            print('cluster LiteX block: the cold quorum refused a second writer after the committed reply was lost', flush=True)
            return
        after = grant_status(2)
        if opts.litex_card_preboot:
            require(len(after['grants']) == 1 and after['grants'][0]['holder'] == WRITERS[1] and
                    after['grants'][0]['mode'] == 'write', 'uncertain BOOT did not retain only the fresh writer')
            print('cluster LiteX block: only the second writer remained after the unacknowledged BOOT', flush=True)
            return
        require(not after['grants'] and after['applied_index'] > before['applied_index'],
                f'card did not return the quorum writer: {after}')
        print('cluster LiteX block: a second holder read the exact synced block after cold boot', flush=True)

    try:
        voters = {i: voter(i) for i in peers}
        elected = wait_ready(voters)
        if opts.litex_card:
            card_roundtrip(voters, elected)
            return
        for n in (1, 2):
            if n == 2 and opts.socket_refusal:
                before = grant_status(3)
                require(not before['grants'], f'original writer did not return: {before}')
                # This filename can be inspected but cannot be bound as a Unix socket.
                refused, name = holder(3, 'x' * 120)
                require(refused[0].wait(timeout=12) == 1 and not name.exists(), 'invalid guest socket was not refused')
                require(any('path must be shorter' in line for line in lines(refused)), 'not a listener path refusal')
                after = grant_status(3)
                print(f'guest block: socket refusal grant view {before} -> {after}', flush=True)
                require(all(after[k] == before[k] for k in ('pool_id', 'dataset_id', 'applied_index',
                            'grants', 'own_pending_writer_ticket')) and not list(name.parent.glob('*.once')),
                        'failed socket bind activated the holder or changed quorum state')
            owner, sock = holder(n)
            if n == 2 and opts.no_confirm:
                wait(owner, 'tidefsctl block cluster-guest: writer grant busy; no device attached')
                require(owner[0].wait(timeout=10) == 1 and not sock.exists(), 'unfenced grant exposed another socket')
                print('guest block: unconfirmed fence prevented fresh attach', flush=True)
                return
            wait(owner, 'cluster guest block: writer serving; voter=')
            until = time.monotonic() + 10
            while not sock.is_socket() and owner[0].poll() is None and time.monotonic() < until:
                time.sleep(.025)
            require(sock.is_socket(), 'guest socket not bound')
            mode = 'cluster-write' if n == 1 else 'cluster-reopen'
            vm = start(f'guest{n}', [HERE / 'run-vmm.sh', opts.kernel, opts.initrd, sock, f'tidefs_probe={mode}'])
            if n == 1:
                print(wait(vm, 'cluster guest: first write and flush completed'), flush=True)
                leader = voters[elected][0]
                require(leader.poll() is None, 'voter stopped before its scheduled cut')
                leader.kill()
                require(leader.wait(timeout=5) == -signal.SIGKILL, 'leader not killed')
                send(vm, 'VOTER STOPPED')
                print(wait(vm, 'cluster guest: second write and flush completed'), flush=True)
                print(wait(vm, 'cluster guest: driver rebind verified'), flush=True)
            else:
                print(wait(vm, 'cluster guest: fresh attachment verified'), flush=True)
            require(vm[0].wait(timeout=45) == 0, 'VMM did not exit cleanly')
            require(wait(vm, 'guest-block probe exit=') == 'guest-block probe exit=0', 'guest probe failed')
            marker = 'Confirm consumer fencing on stdin: '
            token = wait(owner, marker)[len(marker):]
            require(not sock.exists(), 'old socket still present after drain')
            if not opts.no_confirm:
                # The sole VMM has exited. No snapshot or frontend restart shares this mapping.
                send(owner, token)
            owner[0].stdin.close()
            require(owner[0].wait(timeout=45) == int(opts.no_confirm), 'unexpected grant return')
            if opts.no_confirm:
                wait(owner, 'tidefsctl block cluster-guest: controller did not attest')
            else:
                print(wait(owner, 'cluster guest block: writer grant returned at committed index'), flush=True)
    finally:
        for p in reversed(processes):
            if p.poll() is None:
                try:
                    os.killpg(p.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            p.wait(timeout=10)
            if not p.stdin.closed:
                p.stdin.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    fault = p.add_mutually_exclusive_group()
    fault.add_argument('--no-confirm', action='store_true')
    fault.add_argument('--socket-refusal', action='store_true')
    fault.add_argument('--litex-card', type=lambda s: Path(s).resolve(),
                       help='test the packaged LiteX card owner instead of vhost-user-blk; kernel has built-in virtio-fs')
    card_fault = p.add_mutually_exclusive_group()
    card_fault.add_argument('--litex-card-lost-commit', action='store_true',
                            help='withhold the committed block reply and refuse a successor after cold voter restart')
    card_fault.add_argument('--litex-card-lost-return', action='store_true',
                            help='withhold a clean block return receipt and recover the exact history before cold boot')
    p.add_argument('--litex-card-file', type=Path,
                   help='use two already enrolled filesystem card owners in the block roundtrip')
    p.add_argument('--litex-card-packet', action='store_true',
                   help='open two raw Ethernet ports for the dual quorum card run')
    p.add_argument('--litex-card-failover', action='store_true',
                   help='sync the file during block majority loss, then restore a block majority')
    p.add_argument('--litex-card-cut-write', action='store_true',
                   help='stop the block leader without delivering its second write reply')
    p.add_argument('--litex-card-guest-loss', action='store_true',
                   help='kill the guest after syncing an ext4 rename and replay the journal on cold boot')
    p.add_argument('--litex-card-preboot', action='store_true',
                   help='verify unused block return on file refusal, then withhold the next BOOT acknowledgement')
    p.add_argument('cli', type=lambda s: Path(s).resolve())
    p.add_argument('kernel', type=lambda s: Path(s).resolve())
    p.add_argument('initrd', nargs='?', type=lambda s: Path(s).resolve())
    p.add_argument('logs', type=lambda s: Path(s).resolve())
    opts = p.parse_args()
    if (opts.litex_card_lost_commit or opts.litex_card_lost_return) and not opts.litex_card:
        p.error('card faults require --litex-card')
    if opts.litex_card_file and (not opts.litex_card or opts.litex_card_lost_commit):
        p.error('--litex-card-file requires --litex-card without --litex-card-lost-commit')
    if (opts.litex_card_packet or opts.litex_card_failover or opts.litex_card_cut_write or opts.litex_card_guest_loss or
            opts.litex_card_preboot) and not opts.litex_card_file:
        p.error('dual card variants require --litex-card-file')
    if (sum((opts.litex_card_cut_write, opts.litex_card_failover, opts.litex_card_guest_loss,
             opts.litex_card_preboot, opts.litex_card_lost_return)) > 1 or
            (opts.litex_card_packet and (opts.litex_card_preboot or opts.litex_card_lost_return))):
        p.error('select one fault; preboot and lost-return use private fixture sockets')
    if bool(opts.litex_card) == bool(opts.initrd):
        p.error('supply the initrd for vhost-user-blk, or omit it with --litex-card')
    if opts.litex_card:
        require(os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net') and os.geteuid() == 0,
                'the LiteX block fixture requires root in an isolated network namespace')
    os.umask(0o077)
    opts.logs.mkdir()
    with tempfile.TemporaryDirectory(prefix='guest-', dir=opts.logs.parent) as tmp:
        run(opts, Path(tmp))


if __name__ == '__main__':
    main()
