#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the packaged canonical filesystem through separate Linux voter and FUSE VMs."""
import argparse
from contextlib import ExitStack, contextmanager, nullcontext
import errno
import hashlib
import json
import os
from pathlib import Path
import runpy
import selectors
import shutil
import socket
import stat
import subprocess as sp
import time

from reply_cut import EDIT
from seed import DATA, FS, POOL, Lab as Seed, durable, fingerprint, require

HERE = Path(__file__).resolve().parent
journal_commands = runpy.run_path(str(HERE.parent / 'quorum_journal.py'))['journal_commands']
VOTERS = (1, 2, 3)
BLOCK = 4096
RETURN = b'tidefs-return/1'
LABEL_AREA = 1 << 20
REUSE_WARM = 7
CROSS_WARM = 5
ABANDONED = b'abandoned bytes; no root or journal names this slot'.ljust(BLOCK, b'\0')


@contextmanager
def block_view(image, *, read_only=False, size=None):
    flags = ['--read-only'] if read_only else []
    if size is not None:
        flags += ['--sizelimit', str(size)]
    loop = sp.check_output(['losetup', '--find', '--show', '--sector-size', '4096',
                            *flags, image], text=True, timeout=5).strip()
    try:
        yield Path(loop)
    finally:
        sp.run(['losetup', '--detach', loop], check=True, timeout=5)


def check_install_cut(size, seed, provision, seed_cmd, root, partial):
    with partial.open('xb') as blank:
        blank.truncate(size)
    empty = fingerprint(partial)
    with block_view(partial) as device:
        install = (*provision, '--root', root, '--target-device', device)
        # Execute at least one positioned payload write, then interrupt the
        # installer before the next write. This is a process cut, not power loss.
        proc = sp.run(['strace', '-qq', '-e', 'trace=pwrite64', '-e',
                       'inject=pwrite64:signal=SIGKILL:when=2', '-o',
                       str(partial.with_suffix('.trace')), seed.cli, *install],
                      capture_output=True, timeout=15)
        require(proc.returncode != 0 and not proc.stdout and fingerprint(partial) != empty,
                'interrupted install did not leave partial data without success')
        trace = partial.with_suffix('.trace').read_text()
        require('SIGKILL' in trace and 'pwrite64' in trace, 'did not cut a positioned write')
        with partial.open('rb') as member:
            require(member.read(4096) == bytes(4096), 'cut exposed a primary label')
        refused = seed.run(*seed_cmd, device, check=False)
        require(refused.returncode == 1 and not refused.stdout and b'LabelMismatch' in refused.stderr,
                'interrupted install yielded a verified seed')
        before = fingerprint(partial)
        refused = seed.run(*install, check=False)
        require(refused.returncode == 1 and not refused.stdout and b'SeedTargetNotBlank' in refused.stderr
                and fingerprint(partial) == before, 'retry silently overwrote interrupted installation')
    print('process cut left an unselectable nonblank seed without a primary label', flush=True)


def retry_cuts(opts):
    # Fresh admission already includes two interruptions. At compact
    # capacity the first loss alone cannot leave only one retry.
    if not opts.repair_full_window or opts.split_replay_cut:
        return 0
    return 1 + opts.repeat_replay_cut


def lost_provision_report(cli, args, expected, receipt):
    with open('/dev/full', 'wb') as full:
        result = sp.run([cli, *args], stdout=full, stderr=sp.PIPE, text=True, timeout=15)
    require(result.returncode == 1 and expected in result.stderr and receipt in result.stderr
            and 'panicked' not in result.stderr,
            f'expected completed provisioning with a lost receipt: {result.returncode} {result.stderr!r}')


def stage(opts):
    out = opts.output
    seed = Seed(opts.cli, out)
    helpers = runpy.run_path(str(HERE.parent / 'clustered-ublk-cut/run.py'))
    runtime = runpy.run_path(str(HERE.parent / 'power-cut/run.py'))['elf_runtime_paths']
    cert = out / 'cert'
    cert.mkdir()
    helpers['certificates'](cert)
    roots = set()
    for i in VOTERS:
        capacity = opts.member_mib << 20
        if opts.reuse_cut:
            capacity = 2 * LABEL_AREA + 64 * BLOCK
        elif opts.split_replay_cut:
            # Enrollment, seven overwrites, two windows plus takeover.
            capacity = 2 * LABEL_AREA + (21 + 7 * 6 + 2 * 33) * BLOCK
        elif opts.repair_full_window:
            # The seed and first reservation end at block 53. One takeover
            # allocator plus five rename or six byte-edit frames per retry.
            charge = 6 if opts.operation == 'rename' else 7
            retries = 1 + retry_cuts(opts)
            capacity = 2 * LABEL_AREA + (53 + retries * charge) * BLOCK
        fmt = ('--reclaimable',) if opts.reuse_cut else ()
        seed.run('pool', 'create', POOL, *seed.member(i)[1], '--file-devices',
                 '--member-bytes', str(capacity), *fmt)
        seed.run('filesystem', 'create', f'{POOL}/{FS}', *seed.member(i)[1])
        with seed.mounted(i) as mount:
            durable(mount / 'source', DATA)
        root = seed.seed(i)
        roots.add(root)
        image, common = seed.member(i)
        directory = out / f'build-state-{i}'
        directory.mkdir(mode=0o700)
        journal = directory / 'journal'
        enroll = ('cluster', 'filesystem-enroll', f'{POOL}/{FS}',
                  '--canonical-member', f'{i:02x}' * 16)
        if opts.raw_members:
            seed_cmd = ('cluster', 'filesystem-seed', f'{POOL}/{FS}',
                        '--canonical-member', f'{i:02x}' * 16, '--devices')
            provision = ('cluster', 'filesystem-install-seed', f'{POOL}/{FS}',
                         *common)
            size = image.stat().st_size
            before = fingerprint(image)
            raw = out / f'member-{i}.raw'
            with raw.open('xb') as blank:
                blank.truncate(size)
            zero = fingerprint(raw)
            if i == 1:
                with block_view(raw, size=size - 4096) as short:
                    refused = seed.run(*provision, '--root', root, '--target-device', short, check=False)
                    require(refused.returncode == 1 and not refused.stdout
                            and b'InvalidCapacity' in refused.stderr, 'accepted different block capacity')
                require(fingerprint(raw) == zero, 'wrong capacity changed device bytes')
                with block_view(raw) as device:
                    refused = seed.run(*provision, '--root', '0' * 64, '--target-device', device, check=False)
                    require(refused.returncode == 1 and not refused.stdout
                            and b'FilesystemBindingMismatch' in refused.stderr, 'accepted a different seed')
                require(fingerprint(raw) == zero, 'wrong seed changed device bytes')
                if opts.seed_install_cut:
                    check_install_cut(size, seed, provision, seed_cmd, root, out / 'install-cut.raw')
            with block_view(raw) as device:
                args = (*enroll, '--devices', device, '--root', root,
                        '--slot', str(i), '--state-dir', journal)
                install = (*provision, '--root', root, '--target-device', device)
                if i == 1:
                    claim = os.open(device, os.O_RDONLY | os.O_EXCL)
                    try:
                        refused = seed.run(*install, check=False)
                        require(refused.returncode == 1 and not refused.stdout
                                and b'MemberBusy' in refused.stderr, 'installer bypassed a device claim')
                    finally:
                        os.close(claim)
                    require(fingerprint(raw) == zero, 'busy install changed device bytes')
                lose_receipt = i == 1 and opts.provision_stdout_full
                if lose_receipt:
                    lost_provision_report(seed.cli, install, f'filesystem seed installed on {device} with root {root}',
                                          'verify the installed member with cluster filesystem-seed instead of reinstalling')
                else:
                    require(json.loads(seed.run(*install).stdout) == {'root': root}, 'wrong installer receipt')
                require(fingerprint(raw) == before
                        and fingerprint(image) == before, 'installed image differs or changed source')
                if i == 1:
                    refused = seed.run(*install, check=False)
                    require(refused.returncode == 1 and not refused.stdout
                            and b'SeedTargetNotBlank' in refused.stderr and fingerprint(raw) == before,
                            'second install changed a nonblank member')
                    node = device.stat()
                    alias = out / 'alias-block'
                    os.mknod(alias, 0o600 | stat.S_IFBLK, node.st_rdev)
                    try:
                        claim = os.open(device, os.O_RDONLY | os.O_EXCL)
                        try:
                            refused = seed.run(*seed_cmd, alias, check=False)
                            require(refused.returncode == 1 and not refused.stdout
                                    and b'MemberBusy' in refused.stderr, 'seed bypassed an exclusive device claim')
                            rejected = seed.run(*args, '--create', check=False)
                            require(rejected.returncode == 1 and not rejected.stdout
                                    and b'MemberBusy' in rejected.stderr and not journal.exists(),
                                    'enrollment bypassed a device claim or created a journal')
                        finally:
                            os.close(claim)
                    finally:
                        alias.unlink()
                seen = json.loads(seed.run(*seed_cmd, device).stdout)
                require(seen['root'] == root and fingerprint(raw) == before,
                        'block seed differs from the verified file seed or changed the media')
                if lose_receipt:
                    lost_provision_report(seed.cli, (*args, '--create'),
                                          f'filesystem enrollment created for slot {i} at {journal}',
                                          'verify with the same operands without --create')
                    def custody():
                        return fingerprint(raw), journal.stat().st_ino, {
                            p.name: (p.stat().st_ino, fingerprint(p)) for p in journal.iterdir()
                        }
                    bound = custody()
                    refusal = seed.run(*args, '--create', check=False)
                    require(refusal.returncode == 1 and not refusal.stdout and custody() == bound,
                            'second create changed the original enrollment')
                    lost_provision_report(seed.cli, args, f'filesystem enrollment verified for slot {i} at {journal}',
                                          'verify with the same operands without --create')
                    verified = json.loads(seed.run(*args).stdout)
                    require(verified['slot'] == i and verified['pool_id'] == POOL and verified['dataset_id'] == FS
                            and custody() == bound, 'offline verification changed the installed enrollment')
                    print('FS-PROVISION-STDOUT-FULL: recovered the exact seed and journal without rewriting them', flush=True)
                else:
                    seed.run(*args, '--create')
                    seed.run(*args)
        else:
            seed.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}', *common, '--root', root,
                     '--slot', str(i), '--state-dir', journal, '--create')
            shutil.copyfile(image, directory / 'member')
    require(len(roots) == 1, 'independent members do not share the logical seed')
    if opts.expect_foreign_window_refusal:
        raw = out / 'member-1.raw'
        other = out / 'member-2.raw'
        original = windows(raw)[0]
        wrong = windows(other)[0]
        require(original[:8] == wrong[:8] == b'TIDEWIN1' and original != wrong,
                'test needs two valid seals from different voters')
        def write_primary(sector):
            with raw.open('r+b', buffering=0) as f:
                require(os.pwrite(f.fileno(), sector, 3 * BLOCK) == BLOCK, 'short test seal write')
                os.fsync(f.fileno())
        write_primary(wrong)
        before = fingerprint(raw)
        with block_view(raw) as device:
            refused = seed.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}',
                               '--canonical-member', '01' * 16, '--devices', device,
                               '--root', root, '--slot', '1',
                               '--state-dir', out / 'build-state-1/journal', check=False)
        require(refused.returncode == 1 and not refused.stdout and fingerprint(raw) == before,
                'foreign but intact seal was ignored or the member changed')
        write_primary(original)
        print('intact foreign append window refused without a member write', flush=True)

    root = roots.pop()
    inputs = out / 'inputs.txt'
    with inputs.open('x') as meta:
        for path in (opts.cli, opts.kernel, opts.busybox):
            print(f'{fingerprint(path)}  {path}', file=meta)
        print(f'seed {root}', file=meta)
    for i in (*VOTERS, 4, 5):
        state = out / f'state-{i}.raw'
        with state.open('xb') as f:
            f.truncate(32 << 20)
        args = ('-d', out / f'build-state-{i}') if i in VOTERS else ()
        sp.run(['mkfs.ext4', '-q', *args, state], check=True)
    base = out / 'boot-files'
    for directory in ('bin', 'dev', 'proc', 'sys', 'run', 'state', 'mnt', 'cert'):
        (base / directory).mkdir(parents=True, exist_ok=True)
    shutil.copyfile(opts.cli, base / 'bin/tidefsctl')
    shutil.copyfile(opts.busybox, base / 'bin/busybox')
    if opts.native_holder:
        shutil.copyfile(opts.native_holder, base / 'tidefs_posix_vfs.ko')
    shutil.copyfile(HERE / 'machine_init', base / 'init')
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            HERE / 'machine_consumer.c', '-o', base / 'bin/consumer'], check=True)
    if opts.native_staged_stop:
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                HERE / 'hold-native-stage.c', '-o', base / 'bin/hold-native-stage'], check=True)
    if opts.replay_cut:
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                HERE / 'hold-root-copy.c', '-o', base / 'bin/hold-root-copy.so', '-ldl'], check=True)
    for executable in ('init', 'bin/tidefsctl', 'bin/busybox'):
        (base / executable).chmod(0o755)
    for name in ('sh', 'mount', 'umount', 'ip', 'cat', 'mkdir', 'chmod', 'grep', 'sleep', 'poweroff', 'sha256sum', 'insmod', 'mkfifo'):
        (base / 'bin' / name).symlink_to('busybox')
    for path in runtime(opts.cli):
        target = base / path.relative_to('/')
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, target)
        target.chmod(0o755)
    for name, value in (('pool', POOL), ('dataset', FS), ('seed', root)):
        (base / name).write_text(value + '\n')
    public = ('ca.der', *(f'{role}{i}.der' for role in 'vsw' for i in VOTERS))
    for name in public:
        shutil.copyfile(cert / name, base / 'cert' / name)
    for i in (*VOTERS, 4, 5):
        (base / 'slot').write_text(f'{i}\n')
        (base / 'member').write_text(f'{i:02x}' * 16 + '\n')
        keys = (f'v{i}.key', f's{i}.key') if i in VOTERS else (f'w{i-3}.key',)
        if i == 5 and (opts.holder_return_cut or opts.native_owner_loss
                       or opts.native_staged_stop or opts.native_recall == 'retain'):
            keys += ('w3.key',)
        for name in keys:
            path = base / 'cert' / name
            shutil.copyfile(cert / name, path)
            path.chmod(0o600)
        helpers['archive'](base, out / f'boot-{i}.gz')
        for name in keys:
            (base / 'cert' / name).unlink()
    return root, helpers


class Machines:
    def __init__(self, opts, stack, helpers, *, tap_prefix=None):
        self.opts = opts
        self.tap_prefix = tap_prefix
        self.segment = helpers['tcp_segment']
        self.offers_alpn = helpers['offers_alpn']
        self.drop_edit = False
        self.edit_flows = set()
        self.requests = set()
        self.first_edit_reply = None
        self.held_native_reply = None
        self.warm_reply_at_cut = False
        self.leader_at_cut = None
        self.cut_return = False
        self.return_intercepted = False
        self.stack = stack
        self.selector = stack.enter_context(selectors.DefaultSelector())
        self.active = {}
        self.messages = {}
        self.boots = set()
        self.mac = {i: bytes((2, 0, 0, 23, 0, i)) for i in range(1, 6)}
        self.media = {p: (p.stat().st_dev, p.stat().st_ino) for p in
                      opts.output.glob('*.raw')}

    def start(self, slot, round_name, mode='voter', root_cut='none'):
        require(slot not in self.active, f'disk already active: {slot}')
        out = self.opts.output
        if self.tap_prefix is None:
            guest, switch = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
            netdev, fds = f'socket,id=n,fd={guest.fileno()}', (guest.fileno(),)
        else:
            guest = switch = None
            netdev, fds = f'tap,id=n,ifname={self.tap_prefix}{slot},script=no,downscript=no', ()
        with guest if guest is not None else nullcontext():
            args = ['qemu-system-x86_64', '-machine', f'q35,accel={self.opts.accel}',
                    '-cpu', 'host' if self.opts.accel == 'kvm' else 'max', '-smp', '2', '-m', '768',
                    '-no-user-config', '-nodefaults', '-display', 'none', '-monitor', 'none',
                    '-serial', 'stdio', '-no-reboot', '-kernel', str(self.opts.kernel),
                    '-initrd', str(out / f'boot-{slot}.gz'), '-append',
                    f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 net.ifnames=0 tfs_mode={mode} '
                    f'tfs_operation={self.opts.operation} tfs_raw={int(self.opts.raw_members)} '
                    f'tfs_measure={int(self.opts.measure_raw_frontier)} tfs_root_cut={root_cut} '
                    f'tfs_reuse={int(self.opts.reuse_cut)} tfs_warm_reply={int(self.opts.warm_reply_cut)} '
                    f'tfs_split={int(self.opts.split_replay_cut)} tfs_minority={int(self.opts.minority)} '
                    f'tfs_return_cut={int(self.opts.holder_return_cut)} '
                    f'tfs_native={int(bool(self.opts.native_holder) and slot == 4)} '
                    f'tfs_third_writer={int(self.opts.holder_return_cut or self.opts.native_owner_loss
                                            or self.opts.native_staged_stop
                                            or self.opts.native_recall == "retain")}',
                    '-netdev', netdev,
                    '-device', f'virtio-net-pci,netdev=n,mac={self.mac[slot].hex(":")}']
            path = out / f'state-{slot}.raw'
            st = path.stat()
            require((st.st_dev, st.st_ino) == self.media[path], f'disk replaced: {path}')
            args += ['-drive', f'if=none,id=d,file={path},format=raw,cache=none',
                     '-device', 'virtio-blk-pci,drive=d,serial=fs-state']
            if self.opts.raw_members and slot in VOTERS:
                member = out / f'member-{slot}.raw'
                st = member.stat()
                require((st.st_dev, st.st_ino) == self.media[member], f'member replaced: {member}')
                args += ['-drive', f'if=none,id=m,file={member},format=raw,cache=none',
                         '-device', 'virtio-blk-pci,drive=m,serial=fs-member,logical_block_size=4096,physical_block_size=4096']
            proc = sp.Popen(args, pass_fds=fds, stdin=sp.PIPE,
                            stdout=sp.PIPE, stderr=sp.STDOUT)
        log = (out / f'{round_name}-{slot}.log').open('xb')
        self.stack.callback(log.close)
        self.stack.callback(self.clean, proc, switch)
        self.active[slot] = (proc, switch, log, bytearray())
        self.messages[slot] = []
        self.selector.register(proc.stdout, selectors.EVENT_READ, (slot, False))
        if switch is not None:
            switch.setblocking(False)
            self.selector.register(switch, selectors.EVENT_READ, (slot, True))

    @staticmethod
    def clean(proc, switch):
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=10)
        proc.stdin.close()
        proc.stdout.close()
        if switch is not None:
            switch.close()

    def stop(self, slot, cut):
        proc, switch, log, _ = self.active.pop(slot)
        if switch is not None:
            self.selector.unregister(switch)
        self.selector.unregister(proc.stdout)
        if cut:
            require(proc.poll() is None, f'VM {slot} not live at cut')
            proc.kill()
            require(proc.wait(timeout=10) == -9, f'VM {slot} did not receive abrupt cut')
            log.write(b'\nHOST: SIGKILL QEMU\n')
            log.flush()
        else:
            require(proc.wait(timeout=10) == 0, f'holder VM {slot} failed to power off')
        if switch is not None:
            switch.close()

    def send(self, slot, command):
        proc = self.active[slot][0]
        proc.stdin.write(command.encode() + b'\n')
        proc.stdin.flush()

    def heard(self, slot, marker):
        return any(marker in line for line in self.messages.get(slot, ()))

    def status(self, marker):
        prefix = f'FS-STATUS-{marker} '
        return next(json.loads(line.removeprefix(prefix)) for line in self.messages[5]
                    if line.startswith(prefix))

    def member_reads(self, slot):
        return [int(line.split()[-1]) for line in self.messages[slot]
                if line.startswith('FS-MEMBER-READ-SECTORS ')]

    def intercept(self, slot, dest, frame):
        if not (self.opts.reply_cut or self.opts.native_owner_loss) or 4 not in (slot, dest):
            return False
        tcp = self.segment(frame)
        if tcp is None:
            return False
        src, dst, flags, payload = tcp
        if slot == 4 and dest in VOTERS and dst == 17660:
            flow = dest, src
            if self.offers_alpn(payload, EDIT):
                self.edit_flows.add(flow)
            if payload.startswith(b'\x17\x03\x03') and flow in self.edit_flows:
                # The client authentication and edit follow the initial server
                # flight. Do not cut the TLS handshake before a request arrives.
                self.requests.add(flow)
        elif dest == 4 and slot in VOTERS and src == 17660 and (slot, dst) in self.requests:
            flow = slot, dst
            # A framed reply is one TLS application record: the 84-byte
            # envelope and 93-byte result plus TLS tag and content type.
            reply = (len(payload) >= 199 and payload[:3] == b'\x17\x03\x03'
                     and int.from_bytes(payload[3:5], 'big') == 194)
            if not self.drop_edit:
                return False
            if self.opts.native_owner_loss:
                if reply and self.held_native_reply is None:
                    self.held_native_reply = frame
                return bool(payload or flags & 5)
            if self.opts.warm_reply_cut:
                if not reply:
                    return False
                # The guest waits for the first successful pwrite and fsync
                # before its second edit. Do not count a TCP retransmission.
                tcp_start = 14 + (frame[14] & 15) * 4
                seq = frame[tcp_start + 4:tcp_start + 8]
                if self.first_edit_reply is None:
                    self.first_edit_reply = flow, seq, time.monotonic()
                    return False
                first_flow, first_seq, forwarded_at = self.first_edit_reply
                if flow == first_flow and seq == first_seq:
                    return False
                if self.leader_at_cut is None:
                    # Keep the flow verdict for the reply that selects the cut.
                    self.warm_reply_at_cut = flow == first_flow
                    interval = 1000 * (time.monotonic() - forwarded_at)
                    print(f'edit reply cut: same TCP flow={self.warm_reply_at_cut}; '
                          f'{interval:.2f} ms between observed replies', flush=True)
            if self.leader_at_cut is None and reply:
                self.leader_at_cut = slot
            return bool(payload or flags & 5)
        return False

    def console_phase(self, slot):
        messages = self.messages[slot]
        for line in reversed(messages):
            if line.startswith('FS-STAGE '):
                return line.removeprefix('FS-STAGE ')
            if line.startswith('FS-BOOT '):
                return 'state disk mounted'
            if line.startswith(f'cluster voter {slot}: '):
                if 'confirmed a fresh majority' in line:
                    return 'fresh majority reported'
                if 'holder service on' in line:
                    return 'holder listener ready'
                if 'listening on' in line:
                    return 'voter listener ready'
        if messages or self.active[slot][3]:
            return 'console output without a stage marker'
        return 'no serial output'

    def wait(self, reason, ready, seconds=30):
        stop_at = time.monotonic() + seconds
        while not ready():
            left = stop_at - time.monotonic()
            if left <= 0:
                phases = '; '.join(f'VM {slot}: {self.console_phase(slot)}' for slot in sorted(self.active))
                raise RuntimeError(f'timeout: {reason}; {phases or "no active guests"}')
            for key, _ in self.selector.select(min(left, .5)):
                slot, network = key.data
                if slot not in self.active:
                    continue
                proc, link, log, partial = self.active[slot]
                if network:
                    try:
                        frame = link.recv(65536)
                    except BlockingIOError:
                        continue
                    if len(frame) < 14:
                        continue
                    for dest, (_, peer, _, _) in list(self.active.items()):
                        if dest != slot and (frame[:6] == self.mac[dest] or frame[0] & 1):
                            if self.cut_return and slot == 4 and dest in VOTERS:
                                tcp = self.segment(frame)
                                if tcp and tcp[1] == 17660 and self.offers_alpn(tcp[3], RETURN):
                                    require(self.heard(4, 'FS-COLD-QUORUM-EXACT'),
                                            'return cut preceded final synced FUSE read')
                                    self.stop(4, cut=True)
                                    self.cut_return = False
                                    self.return_intercepted = True
                                    print('killed the FUSE holder before delivering the return TLS ClientHello',
                                          flush=True)
                                    break
                            if self.intercept(slot, dest, frame):
                                # Combined cuts withhold the reply now, but let
                                # the commit reach the target before killing both.
                                if self.leader_at_cut == slot and not self.opts.replay_cut:
                                    self.stop(slot, cut=True)
                                    print(f'killed leader VM {slot} before its TLS edit reply reached FUSE', flush=True)
                                    break
                                continue
                            try:
                                peer.send(frame)
                            except (BlockingIOError, ConnectionRefusedError):
                                pass
                            except OSError as err:
                                if dest in VOTERS or err.errno != errno.ENOTCONN:
                                    raise
                    continue
                data = os.read(proc.stdout.fileno(), 65536)
                if not data:
                    require(slot not in VOTERS and (self.heard(slot, 'FS-COMMITTED-RETURN')
                                                    or self.heard(slot, 'FS-BLOCKED-SUCCESSOR')
                                                    or self.heard(slot, 'FS-NATIVE-STALE-REFUSED')
                                                    or self.heard(slot, 'FS-NATIVE-DRAIN-RETAINED')),
                            f'unexpected console EOF: VM {slot}: {self.console_phase(slot)}')
                    self.stop(slot, cut=False)
                    continue
                log.write(data)
                log.flush()
                partial.extend(data)
                while b'\n' in partial:
                    line, _, tail = partial.partition(b'\n')
                    partial[:] = tail
                    msg = line.rstrip(b'\r').decode(errors='replace')
                    self.messages[slot].append(msg)
                    require(not any(k in msg for k in ('FS-FAIL:', 'Kernel panic', 'BUG:')),
                            f'VM {slot}: {msg}')
                    if msg.startswith('FS-BOOT '):
                        _, identity, boot = msg.split()
                        require(int(identity) == slot and boot not in self.boots, 'reused boot')
                        self.boots.add(boot)
                require(len(partial) < 65536, 'oversized guest console line')

    def quorum(self, votes):
        return all(self.heard(slot, 'holder service on') for slot in votes) and any(
            self.heard(slot, 'confirmed a fresh majority') for slot in votes)


def committed_edits(journal, expected_count):
    return journal_edits(journal, expected_count, committed_only=True)


def journal_edits(journal, expected_count, *, committed_only, candidate=False):
    edits = filesystem_decisions(journal, committed_only=committed_only, candidate=candidate)
    for index, payload in edits:
        require(not payload.startswith(b'N'), f'{journal}: unexpected space refusal at index {index}')
    require(len(edits) == expected_count, f'{journal}: got {len(edits)} edits, expected {expected_count}')
    return edits


def filesystem_decisions(journal, *, committed_only, candidate=False):
    tags = (b'TFSRENA1', b'DFSRENA1', b'TFSWRIT1', b'TFSSIZE1', b'NFSRENA1', b'NFSWRIT1', b'NFSSIZE1')
    return tuple((index, payload) for _, index, payload in
                 journal_commands(journal, committed_only=committed_only, candidate=candidate)
                 if payload.startswith(tags))


def cold_journal(opts, slot, name):
    # ext4 recovery may write, so operate on a copy of the stopped VM's state disk.
    scratch = opts.output / name
    scratch.mkdir(mode=0o700)
    state = scratch / 'disk.raw'
    shutil.copyfile(opts.output / f'state-{slot}.raw', state)
    proc = sp.run(['e2fsck', '-p', state], capture_output=True)
    require(proc.returncode in (0, 1, 2), f'ext4 recovery for {slot}: {proc.stderr!r}')
    sp.run(['debugfs', '-R', 'rdump /journal .', state], cwd=scratch,
           stdout=sp.DEVNULL, stderr=sp.DEVNULL, check=True)
    return scratch


def verify_closed_member(seed, device, root, slot, journal):
    seed.run('cluster', 'filesystem-enroll', f'{POOL}/{FS}',
             '--canonical-member', f'{slot:02x}' * 16, '--devices', device,
             '--root', root, '--slot', str(slot), '--state-dir', journal)


def replay_count(opts):
    if opts.reuse_cut:
        return REUSE_WARM + 1
    if opts.split_replay_cut:
        return CROSS_WARM + 2
    return 1 + opts.warm_reply_cut


def applied_position(path, descriptor):
    offset = int.from_bytes(descriptor[264:272], 'little')
    require(LABEL_AREA <= offset < path.stat().st_size - LABEL_AREA and offset % BLOCK == 0,
            'invalid lifecycle position')
    with path.open('rb', buffering=0) as f:
        frame = os.pread(f.fileno(), BLOCK, offset)
    require(frame[:8] == b'TIDEFRM\0' and frame[64:76] == b'TIDELEAF\x01\0\x0b\0',
            'missing filesystem window binding')
    count = int.from_bytes(frame[176:184], 'little')
    index = int.from_bytes(frame[184:192], 'little')
    return count, index


def check_applied(path, descriptor, edits):
    # Enrollment verifies a valid prefix, not that it includes every edit.
    count, index = applied_position(path, descriptor)
    require(count == len(edits) and index == (edits[-1][0] if edits else 0),
            f'{path.name}: applied {count} edits at {index}, expected {len(edits)} edits')


def check_sealed_records(opts, root):
    # The ext4 journal may still require replay after SIGKILL. Work only on
    # copies; neither the original media nor the TideFS journal is repaired.
    checked = []
    for i in VOTERS:
        scratch = cold_journal(opts, i, f'verify-{i}')
        if not opts.raw_members:
            sp.run(['debugfs', '-R', 'dump /member member', scratch / 'disk.raw'], cwd=scratch,
                   stdout=sp.DEVNULL, stderr=sp.DEVNULL, check=True)
        verify = Seed(opts.cli, scratch)

        if opts.raw_members:
            raw = opts.output / f'member-{i}.raw'
            with block_view(raw, read_only=True) as device:
                verify_closed_member(verify, device, root, i, scratch / 'journal')
        else:
            verify_closed_member(verify, scratch / 'member', root, i, scratch / 'journal')
        count = replay_count(opts)
        edits = committed_edits(scratch / 'journal', count)
        path = raw if opts.raw_members else scratch / 'member'
        check_applied(path, max(root_slots(path), key=root_generation), edits)
        if opts.reuse_cut or opts.split_replay_cut:
            require([payload[184:] for _, payload in edits[:-1]] ==
                    [(7).to_bytes(8, 'little') + f'PREFI{i}'.encode() for i in range(1, count)],
                    f'wrong committed warm overwrites on voter {i}')
        if opts.warm_reply_cut:
            require(edits[0][1].startswith(b'TFSWRIT1')
                    and edits[0][1][184:] == (7).to_bytes(8, 'little') + b'FIRST!',
                    f'wrong first acknowledged overwrite on voter {i}')
        payload = edits[-1][1]
        if opts.operation == 'resize':
            require(payload.startswith(b'TFSSIZE1') and payload[184:] == (len(DATA) + 33).to_bytes(8, 'little'),
                    f'wrong committed size on voter {i}')
        elif opts.operation == 'overwrite':
            require(payload.startswith(b'TFSWRIT1') and payload[184:] == (7).to_bytes(8, 'little') + b'QUORUM',
                    f'wrong committed byte range on voter {i}')
        else:
            require(payload.startswith(b'TFSRENA1') and payload.endswith(b'sourcedestination'),
                    f'wrong committed names on voter {i}')
        checked.append(edits)
    require(len(set(checked)) == 1, 'voters disagree on the committed edit records')
    last = checked[0][-1]
    print(f'all three reopened members verified {len(checked[0])} committed edits, last {opts.operation} at index {last[0]}')
    return last


def root_slots(path):
    # Assert raw sectors, not whether an unchecked descriptor can open the member.
    with path.open('rb', buffering=0) as f:
        backup = path.stat().st_size - LABEL_AREA
        sectors = [os.pread(f.fileno(), BLOCK, start + rel)
                   for start in (0, backup) for rel in (BLOCK, 2 * BLOCK)]
    require(all(len(s) == BLOCK and s[:8] == b'TIDEROOT' for s in sectors),
            'missing enrolled root slot')
    return sectors


def root_generation(sector):
    return int.from_bytes(sector[56:64], 'little')


def windows(path):
    with path.open('rb', buffering=0) as f:
        return [os.pread(f.fileno(), BLOCK, start + 3 * BLOCK)
                for start in (0, path.stat().st_size - LABEL_AREA)]


def plant_abandoned_frame(path):
    primary, backup = windows(path)
    require(primary[:8] == b'TIDEWIN1' and primary == backup, 'missing mirrored append window')
    limit = int.from_bytes(primary[40:48], 'little')
    offset = limit - BLOCK
    with path.open('r+b', buffering=0) as f:
        require(os.pread(f.fileno(), BLOCK, offset) == bytes(BLOCK), 'append window ended in used space')
        require(os.pwrite(f.fileno(), ABANDONED, offset) == BLOCK, 'short abandoned write')
        os.fsync(f.fileno())
    return limit


def allocator_frontier(image, root):
    at = int.from_bytes(root[200:208], 'little')
    require(LABEL_AREA <= at < len(image) - LABEL_AREA and at % BLOCK == 0,
            'invalid allocator position')
    frame = image[at:at + BLOCK]
    require(frame[:8] == b'TIDEFRM\0' and frame[64:76] == b'TIDELEAF\x01\0\x02\0',
            'wrong allocator frame')
    rows = int.from_bytes(frame[80:82], 'little')
    require(rows in (0, 1), 'invalid allocator row count')
    return int.from_bytes(frame[88:96], 'little') if rows else len(image) - LABEL_AREA


def cut_crossing(opts, m, slot, member, before):
    stable = max(before, key=root_generation)
    frontier = allocator_frontier(member.read_bytes(), stable)
    seal, other = windows(member)
    require(seal == other and int.from_bytes(seal[40:48], 'little') == frontier + 2 * BLOCK,
            'sixth overwrite would not cross the old seal after two frames')
    m.send(4, 'CROSS')
    m.wait('crossing overwrite staged', lambda: m.heard(slot, 'FS-HOLD-ROOT backup '))
    m.stop(slot, cut=True)
    m.wait('crossing overwrite synced', lambda: m.heard(4, 'FS-CROSS-SYNCED'))
    require(root_slots(member) == before, 'sixth edit already selected')
    records = committed_edits(cold_journal(opts, slot, 'crossing') / 'journal', CROSS_WARM + 1)
    seal, other = windows(member)
    limit = int.from_bytes(seal[40:48], 'little')
    require(seal == other and limit == frontier + 32 * BLOCK,
            f'crossing batch stranded {(limit - frontier) // BLOCK} frames, expected 32')
    check_applied(member, stable, records[:-1])
    abandoned = member.read_bytes()[frontier:limit]
    m.start(slot, 'between-cuts', root_cut='backup')
    m.wait('crossing voter back in service', lambda: m.quorum(VOTERS), 45)
    selected = root_slots(member)
    latest = max(selected, key=root_generation)
    image = member.read_bytes()
    require(selected[:2] == selected[2:] and root_generation(latest) == root_generation(stable) + 2
            and latest[136:200] != stable[136:200] and allocator_frontier(image, latest) == limit + 7 * BLOCK
            and image[frontier:limit] == abandoned, 'wrong takeover or replay at the crossing')
    check_applied(member, latest, records)
    print('sixth overwrite abandoned 32 frames across the seal and replayed in seven', flush=True)
    return selected, records


def interrupted_replay(opts, m, root, slot, member, before, image, prefix):
    m.wait('follower paused before its backup root write', lambda: m.heard(slot, 'FS-HOLD-ROOT backup '))
    if opts.reply_cut:
        m.wait('withheld committed edit reply', lambda: m.leader_at_cut is not None)
        require(m.leader_at_cut != slot, 'replay target sent the edit reply')
        m.stop(m.leader_at_cut, cut=True)
    m.stop(slot, cut=True)
    first_slots = root_slots(member)
    require(first_slots[:2] == first_slots[2:], 'first cut left an unmatched root copy')
    seed_catalog = max(before, key=root_generation)[136:200]
    stable = max(first_slots, key=root_generation)
    require(stable[136:200] == seed_catalog, 'first cut already selected an edited catalog')
    if opts.reply_cut:
        m.wait('kernel reports EIO and keeps the edit pending', lambda: m.heard(4, 'FS-EDIT-REPLY-LOST'))
        m.drop_edit = False
        require(len(m.active) == 2 and 4 in m.active, 'expected a holder and one voter')
        m.send(4, 'MINORITY')
        m.wait('pending fsync and read refused without quorum',
               lambda: m.heard(4, 'FS-PENDING-MINORITY-REFUSED'), 65)
    else:
        m.wait('FUSE mutation and fsync from the surviving quorum', lambda: m.heard(4, 'FS-ACKED-EDIT'))
    count = replay_count(opts)
    scratch = cold_journal(opts, slot, 'before-replay')
    journal = scratch / 'journal'
    first = committed_edits(journal, count)
    check_applied(member, stable, first[:-1])
    if opts.reply_cut:
        dropped = cold_journal(opts, m.leader_at_cut, 'lost-reply') / 'journal'
        require(committed_edits(dropped, count) == first, 'reply and replay journals disagree')
        source = opts.output / f'member-{m.leader_at_cut}.raw'
        selected = root_slots(source)
        require(selected[:2] == selected[2:], 'reply sent before both root copies')
        check_applied(source, max(selected, key=root_generation), first)
        print(f'leader {m.leader_at_cut} lost reply at index {first[-1][0]}; minority refused pending sync',
              flush=True)
    if opts.split_replay_cut:
        seal, other = windows(member)
        frontier = allocator_frontier(member.read_bytes(), stable)
        limit = int.from_bytes(seal[40:48], 'little')
        require(first[:-1] == prefix and before == first_slots and seal == other
                and limit == frontier + 32 * BLOCK and limit + 7 * BLOCK == member.stat().st_size - LABEL_AREA,
                'seventh overwrite did not leave one exact retry after the verified prefix')
    if opts.reuse_cut:
        frontier = allocator_frontier(image, stable)
        current = member.read_bytes()
        reused = [at for at in range(LABEL_AREA, frontier, BLOCK)
                  if image[at:at + BLOCK] != current[at:at + BLOCK]]
        require(len(reused) == 6 and root_slots(member) == before
                and image[frontier:] == current[frontier:]
                and image[:LABEL_AREA] == current[:LABEL_AREA],
                f'first cut did not stage only six reused frames: {reused}')
        with block_view(member, read_only=True) as device:
            verify_closed_member(Seed(opts.cli, scratch), device, root, slot, journal)
        require(member.read_bytes() == current, 'offline verification wrote the cut image')
        print(f'six prefix slots staged below {frontier}; prior roots verified without repair', flush=True)
    print(f'voter {slot} cut before backup root; exact committed edit at index {first[-1][0]}', flush=True)

    abandoned_limit = plant_abandoned_frame(member) if opts.abandoned_frame else None
    for remaining in range(retry_cuts(opts), 0, -1):
        seal, other = windows(member)
        start = int.from_bytes(seal[40:48], 'little')
        end = member.stat().st_size - LABEL_AREA
        demand = 6 if opts.operation == 'rename' else 7
        require(seal == other and seal[:8] == b'TIDEWIN1' and end - start == (remaining + 1) * demand * BLOCK,
                'wrong number of attempts left at retry')
        m.start(slot, f'retry-cut-{remaining}', root_cut='retry')
        m.wait('cold replay paused before backup', lambda: m.heard(slot, 'FS-HOLD-ROOT backup '))
        require(not m.heard(slot, 'listening on') and not m.heard(slot, 'holder service on'),
                'interrupted retry exposed a service')
        m.stop(slot, cut=True)
        roots = root_slots(member)
        retry = max(roots, key=root_generation)
        require(roots[:2] == roots[2:] and root_generation(retry) == root_generation(stable) + 1
                and retry[136:200] == seed_catalog, 'retry selected more than the allocator')
        stable = retry
        check_applied(member, stable, first[:-1])
        scratch = cold_journal(opts, slot, f'retry-journal-{remaining}')
        require(committed_edits(scratch / 'journal', count) == first, 'retry changed the pending edit')
        seal, other = windows(member)
        limit = int.from_bytes(seal[40:48], 'little')
        require(seal == other and end - limit == remaining * demand * BLOCK,
                f'retry left {(end - limit) // BLOCK} frames for {remaining} more attempts')
        if remaining == retry_cuts(opts):
            interrupted_start = start
        else:
            require(member.read_bytes()[interrupted_start:start] == interrupted, 'retry overwrote earlier frames')
        interrupted = member.read_bytes()[interrupted_start:limit]
        print(f'retry stranded {demand} frames, {remaining} attempts remain', flush=True)
    m.start(slot, 'replay-cut', root_cut='primary')
    m.wait('cold replay paused before its primary root write', lambda: m.heard(slot, 'FS-HOLD-ROOT primary '))
    require(not m.heard(slot, 'listening on') and not m.heard(slot, 'holder service on'),
            'replay exposed a service before confirming its root')
    m.stop(slot, cut=True)
    if retry_cuts(opts):
        require(member.read_bytes()[interrupted_start:limit] == interrupted, 'replay overwrote the interrupted retry')
    after = root_slots(member)
    primary = max(after[:2], key=root_generation)
    backup = max(after[2:], key=root_generation)
    parity = root_generation(backup) % 2
    require(primary[136:200] == seed_catalog and backup[136:200] != seed_catalog
            and root_generation(backup) == root_generation(primary) + 1
            and backup[72:104] == primary[-32:]
            and after[1 - parity] == after[3 - parity],
            'final cut did not leave exactly one new, linked catalog in the backup')
    check_applied(member, primary, first[:-1])
    check_applied(member, backup, first)
    if abandoned_limit is not None:
        with member.open('rb', buffering=0) as f:
            require(os.pread(f.fileno(), BLOCK, abandoned_limit - BLOCK) == ABANDONED,
                    'replay overwrote the prior reservation')
        require(int.from_bytes(backup[136:144], 'little') >= abandoned_limit,
                'replay catalog remained in the prior reservation')
        print(f'replay appended above abandoned byte {abandoned_limit - 1}', flush=True)
    if opts.repair_full_window:
        seal, other = windows(member)
        end = member.stat().st_size - LABEL_AREA
        require(seal == other and seal[:8] == b'TIDEWIN1' and int.from_bytes(seal[40:48], 'little') == end,
                'replay did not naturally seal all remaining append credit')
        print(f'raw member append limit matches arena end at {end}', flush=True)
    require(committed_edits(cold_journal(opts, slot, 'after-replay-cut') / 'journal', count) == first,
            'cold replay changed the exact committed edit')
    print(f'voter {slot} cut during cold replay; catalog edit in backup generation {root_generation(backup)} only',
          flush=True)
    (opts.output / 'replay-backup.sector').write_bytes(backup)
    if opts.reuse_cut:
        at = int.from_bytes(backup[136:144], 'little')
        require(LABEL_AREA <= at < frontier and allocator_frontier(member.read_bytes(), backup) >= frontier,
                'cold replay did not select a reused catalog with monotonic frontier')
    return first[-1], parity, backup


def workload(opts):
    root, helpers = stage(opts)
    with ExitStack() as stack:
        m = Machines(opts, stack, helpers)
        initial_cut = 'backup' if opts.replay_cut else 'none'
        for slot in (2, 3):
            m.start(slot, 'initial', root_cut=initial_cut)
        # Genesis requests both enrollment limits. A QEMU launch is not
        # evidence that the peer has reached its authenticated listener.
        m.wait('both enrollment listeners', lambda: all(m.heard(i, 'listening on') for i in (2, 3)), 45)
        m.start(1, 'initial', 'bootstrap', root_cut=initial_cut)
        m.wait('initial majority', lambda: m.quorum(VOTERS), 45)
        leader = next(i for i in VOTERS if m.heard(i, 'confirmed a fresh majority'))
        combined = opts.replay_cut and opts.reply_cut
        rotated = opts.replay_voter == leader
        if rotated:
            # Bootstrap always starts at slot 1. Make it a follower when
            # requested, before mounting or issuing any filesystem edits.
            m.stop(leader, cut=True)
            pair = tuple(i for i in VOTERS if i != leader)
            m.wait('new leader without replay target', lambda: m.quorum(pair), 45)
            m.start(leader, 'rotated', root_cut=initial_cut)
            m.wait('rejoined target', lambda: m.quorum(VOTERS), 45)
            leader = next(i for i in pair if m.heard(i, 'confirmed a fresh majority'))
        mode = (('native-directory-cursor' if opts.native_holder else 'directory-cursor') if opts.directory_cursor else
                f'native-recall-{opts.native_recall}' if opts.native_recall else
                'native-staged-stop' if opts.native_staged_stop else
                'native-owner-loss' if opts.native_owner_loss else
                'lost-replay' if combined else 'lost' if opts.reply_cut else 'first')
        m.start(4, 'consumer', mode)
        m.wait('holder descriptor open', lambda: m.heard(4, 'FS-READY-WRITE'))
        if opts.native_recall:
            retain = opts.native_recall == 'retain'
            require(m.heard(4, 'FS-STAGE native tidefs mounted'), 'first holder was not native')
            m.send(4, 'MUTATE')
            m.wait('synced exact rename before recall', lambda: m.heard(4, 'FS-ACKED-EDIT'))
            if opts.native_recall == 'fault':
                m.wait('a FUSE-backed destination has faulted',
                       lambda: m.heard(4, 'FS-NATIVE-DIRENT-FAULT-HELD'))
            m.start(5, 'recall', 'recall-refused' if retain else 'recall-successor')
            m.wait('the recalled native mount detaches and stops the retained directory',
                   lambda: m.heard(4, 'FS-NATIVE-RECALL-DETACHED')
                   and m.heard(4, 'FS-NATIVE-DETACHED-DIR-REFUSED'))
            if opts.native_recall == 'fault':
                require(m.heard(4, 'FS-NATIVE-DIRENT-FAULT-REFUSED'),
                        'the resumed fault wrote stale dirents or consumed a cookie')
            if retain:
                m.wait('declared drain failure and queued successor withdrawal',
                       lambda: m.heard(4, 'FS-NATIVE-DRAIN-UNCONFIRMED') and 5 not in m.active)
                require(m.heard(5, 'FS-BLOCKED-SUCCESSOR') and not m.heard(5, 'FS-STAGE FUSE mounted')
                        and not m.heard(4, 'FS-NATIVE-DIR-CLOSED'), 'no refusal while the old reference was held')
                m.send(4, 'CLOSE')
                m.wait('old retained directory closes', lambda: 4 not in m.active)
                require(m.heard(4, 'FS-NATIVE-DIR-CLOSED') and not m.heard(4, 'FS-COMMITTED-RETURN'),
                        'the unconfirmed owner returned its grant')
                m.start(5, 'blocked', 'blocked')
                m.wait('fresh writer refused even after the retained fd closed', lambda: 5 not in m.active)
                require(m.heard(5, 'FS-BLOCKED-SUCCESSOR'), 'missing exact retained reservation')
                print('recall timed out with a retained directory; no replacement mounted', flush=True)
            else:
                m.wait('native drain and FUSE successor both returned',
                       lambda: 4 not in m.active and 5 not in m.active)
                require(m.heard(4, 'FS-NATIVE-DIR-CLOSED') and m.heard(4, 'FS-COMMITTED-RETURN')
                        and m.heard(5, 'FS-STAGE FUSE mounted') and m.heard(5, 'FS-REPLACEMENT-EXACT')
                        and m.heard(5, 'FS-COMMITTED-RETURN'), 'no exact clean recall and successor handback')
                print('recall stopped the held directory; its close drained the native mount and admitted a FUSE successor',
                      flush=True)
            for i in VOTERS:
                m.stop(i, cut=True)
            check_sealed_records(opts, root)
            return
        if opts.native_owner_loss or opts.native_staged_stop:
            require(m.heard(4, 'FS-STAGE native tidefs mounted'), 'first holder was not native')
            m.drop_edit = opts.native_owner_loss
            m.send(4, 'MUTATE')
            if opts.native_owner_loss:
                m.wait('hold the committed rename reply', lambda: m.held_native_reply is not None, 15)
                m.send(4, 'CUT')
            else:
                m.wait('a staged kernel rename must lose to explicit STOP',
                       lambda: m.heard(4, 'FS-NATIVE-LATE-PUBLISH-REFUSED'), 15)
                require(m.heard(4, 'FS-NATIVE-RENAME-STAGED'), 'successful kernel STAGE not observed')
            m.wait('transport process died with the mount still attached',
                   lambda: m.heard(4, 'FS-NATIVE-OWNER-CUT'), 10)
            if opts.native_owner_loss:
                m.active[4][1].send(m.held_native_reply)
                print('released the held TLS edit reply only after the transport process died', flush=True)
            else:
                print('STOP rejected publication of the exact already-staged kernel rename', flush=True)
            m.send(4, 'CHECK')
            m.wait('stopped kernel refused stale observations with the mount still attached',
                   lambda: m.heard(4, 'FS-NATIVE-STALE-REFUSED'), 15)
            m.wait('old holder powered off', lambda: 4 not in m.active, 10)
            m.start(5, 'blocked', 'blocked')
            m.wait('replacement refused without return or independent fence',
                   lambda: 5 not in m.active, 30)
            require(m.heard(5, 'FS-BLOCKED-SUCCESSOR') and len(m.boots) == 5,
                    'replacement did not prove refusal')
            for i in VOTERS:
                m.stop(i, cut=True)
            check_sealed_records(opts, root)
            print('exactly one committed rename; old Linux observations refused and custody retained', flush=True)
            return
        if opts.passive_status:
            m.start(5, 'status', 'status')
            m.wait('passive status and denied scope', lambda: m.heard(5, 'FS-STATUS-DENIED '))
            held = m.status('HELD')
            require(held['status'] == 'confirmed' and held['source'] == 'quorum'
                    and held['pool_id'] == POOL and held['dataset_id'] == FS
                    and held['applied_index'] > 0 and held['voter_slot'] == leader
                    and held['grants'] == [{'holder': 'aa' * 16, 'incarnation': 1, 'serial': 1,
                                            'mode': 'write', 'recall_requested': False}]
                    and held == m.status('REPEAT'), 'passive status changed the exact live reservation')
            denied = m.status('DENIED')
            require(denied['status'] == 'unknown' and 'grants' not in denied,
                    'the wrong scope received a reservation view')
            for i in VOTERS:
                if i != leader:
                    m.stop(i, cut=True)
            m.send(5, 'UNKNOWN')
            m.wait('minority status explicitly unknown', lambda: m.heard(5, 'FS-STATUS-UNKNOWN '))
            unknown = m.status('UNKNOWN')
            require(unknown['status'] == 'unknown' and 'grants' not in unknown
                    and 'applied_index' not in unknown,
                    'minority was reported as an empty or confirmed view')
            for i in VOTERS:
                if i != leader:
                    m.start(i, 'status-rejoin')
            m.wait('voters return after the passive status cut', lambda: m.quorum(VOTERS), 45)

        if opts.measure_raw_frontier:
            samples = {i: len(m.member_reads(i)) for i in VOTERS}
            m.wait('idle raw counters', lambda: all(len(m.member_reads(i)) > samples[i] for i in VOTERS))
            before = {i: m.member_reads(i)[-1] for i in VOTERS}
            print(f'raw bytes read before mutation: {[512 * before[i] for i in VOTERS]}', flush=True)
            if opts.expect_bounded:
                require(all(512 * sectors < 1 << 20 for sectors in before.values()),
                        'a raw voter scanned the append suffix before service')
        replay_witness = None
        if opts.replay_cut:
            follower = opts.replay_voter or next(i for i in VOTERS if i != leader)
            member = opts.output / f'member-{follower}.raw'
            if opts.reuse_cut or opts.split_replay_cut:
                warm = REUSE_WARM if opts.reuse_cut else CROSS_WARM
                base = {i: max(map(root_generation, root_slots(opts.output / f'member-{i}.raw')))
                        for i in VOTERS}
                def warmed(i):
                    roots = root_slots(opts.output / f'member-{i}.raw')
                    return roots[:2] == roots[2:] and max(map(root_generation, roots)) == base[i] + warm + 1
                m.send(4, 'WARM')
                m.wait('synced warm overwrites at the consumer and all members',
                       lambda: m.heard(4, 'FS-PREFIX-SYNCED') and all(map(warmed, VOTERS)))
            before = root_slots(member)
            before_image = member.read_bytes() if opts.reuse_cut else None
            m.send(follower, 'ARM-ROOT-CUT')
            m.wait('armed follower', lambda: m.heard(follower, 'FS-ROOT-CUT-ARMED'))
            prefix = None
            if opts.split_replay_cut:
                before, prefix = cut_crossing(opts, m, follower, member, before)
                m.send(follower, 'ARM-ROOT-CUT')
                m.wait('rearmed follower', lambda: m.heard(follower, 'FS-ROOT-CUT-ARMED'))
        # Arm before either edit. A host round trip between the guest's two
        # writes could consume the intentionally short idle reuse window.
        m.drop_edit = opts.reply_cut
        m.send(4, 'WARM' if opts.warm_reply_cut else 'MUTATE')
        if opts.replay_cut:
            replay_witness = interrupted_replay(opts, m, root, follower, member, before, before_image, prefix)
            if opts.repair_full_window or opts.reuse_cut:
                pre_cold_image = member.read_bytes()
                repair_at = (1 + replay_witness[1]) * BLOCK
            if combined:
                # Resolve through the interrupted follower, not the original
                # leader. Never replace the client's mount or descriptor.
                leader = m.leader_at_cut
                m.start(follower, 'repair')
            else:
                leader = follower  # the only stopped voter, not the elected leader
        elif opts.reply_cut:
            m.wait('committed reply dropped and leader stopped', lambda: m.leader_at_cut is not None)
            leader = m.leader_at_cut
            if opts.warm_reply_cut:
                require(m.warm_reply_at_cut, 'dropped edit reply did not use the already authenticated flow')
                print('withheld the second durable reply on the warm edit stream', flush=True)
            m.wait('kernel reports EIO and keeps the write pending', lambda: m.heard(4, 'FS-EDIT-REPLY-LOST'))
            if opts.warm_reply_cut:
                require(m.heard(4, 'FS-WARM-REPLY'), 'first edit did not complete and fsync before the cut')
            m.drop_edit = False
        else:
            m.wait('mutation and fsync', lambda: m.heard(4, 'FS-ACKED-EDIT'))
            if opts.measure_raw_frontier:
                sampled = len(m.member_reads(leader))
                m.wait('sample raw counters after successful fsync',
                       lambda: len(m.member_reads(leader)) > sampled)
                read_bytes = 512 * (m.member_reads(leader)[-1] - before[leader])
                print(f'first mutation: {opts.member_mib} MiB device; leader {leader} read {read_bytes} bytes', flush=True)
                if opts.expect_bounded:
                    require(read_bytes < 1 << 20, 'leader read the raw append suffix again on its first mutation')
            if not opts.minority:
                m.stop(leader, cut=True)
                print(f'killed leader VM {leader} after Linux mutation and fsync returned', flush=True)
        others = tuple(i for i in VOTERS if i != leader)
        if opts.minority:
            for slot in others:
                m.stop(slot, cut=True)
            require(set(m.active) == {leader, 4}, 'minority did not isolate one voter')
            m.send(4, 'MINORITY')
            if opts.directory_cursor:
                label = 'held directory getdents64'
            elif opts.native_holder:
                label = 'warm positive and negative names, held read and stat, and both syncs'
            else:
                label = 'read, write and both syncs'
            m.wait(f'minority {label} refusal', lambda: m.heard(4, 'FS-MINORITY-REFUSED'), 65)
            print(f'Linux refused {label} with only voter {leader} alive', flush=True)
            m.stop(leader, cut=True)
            for slot in VOTERS:
                m.start(slot, 'cold')
            m.wait('cold majority', lambda: m.quorum(VOTERS), 45)
        else:
            m.wait('surviving majority', lambda: m.quorum(others), 45)
        m.send(4, 'CHECK')
        m.wait('open descriptor and exact bytes from a majority',
               lambda: m.heard(4, 'FS-SURVIVING-QUORUM-EXACT'))
        if not opts.minority:
            for slot in others:
                m.stop(slot, cut=True)
            if combined:
                require(member.read_bytes() == pre_cold_image[:repair_at] + replay_witness[2]
                        + pre_cold_image[repair_at + BLOCK:], 'fsync changed more than the missing root')
                print(f'original descriptor synced through pair {others} after replay', flush=True)
            cold = others if combined else VOTERS
            for slot in cold:
                m.start(slot, 'cold')
            m.wait('cold majority', lambda: m.quorum(cold), 45)
        m.cut_return = opts.holder_return_cut
        m.send(4, 'CHECK')
        m.wait('cold read and holder cut or clean return', lambda: 4 not in m.active)
        if opts.holder_return_cut:
            require(m.return_intercepted, 'did not cut the holder before submitting return')
            m.start(5, 'blocked', 'blocked')
            m.wait('distinct writer refused before recovery', lambda: 5 not in m.active)
            require(m.heard(5, 'FS-BLOCKED-SUCCESSOR'), 'distinct holder did not prove refusal')
            elected = next(i for i in VOTERS if m.heard(i, 'confirmed a fresh majority'))
            m.stop(elected, cut=True)
            remaining = tuple(i for i in VOTERS if i != elected)
            m.wait('new leader after the drained holder was lost', lambda: m.quorum(remaining), 45)
            print(f'killed voter {elected} after the holder cut and elected a fresh majority', flush=True)
            m.start(4, 'recover-return', 'recover-return')
            m.wait('cold holder replayed the exact return', lambda: 4 not in m.active, 70)
            require(m.heard(4, 'FS-RECOVERED-RETURN'), 'lost holder did not recover its exact return')
            m.start(elected, 'after-return')
            m.wait('all three voters after return', lambda: m.quorum(VOTERS), 45)
        else:
            require(m.heard(4, 'FS-COLD-QUORUM-EXACT'), 'cold readback marker missing')
        if combined:
            print(f'cold pair {others} returned the grant without leader {leader}', flush=True)
            m.start(leader, 'cold')
            m.wait('all three original voters', lambda: m.quorum(VOTERS), 45)
        if opts.passive_status:
            m.send(5, 'EMPTY')
            m.wait('confirmed empty after return', lambda: m.heard(5, 'FS-STATUS-EMPTY '))
            empty = m.status('EMPTY')
            require(empty['status'] == 'confirmed' and empty['source'] == 'quorum'
                    and empty['grants'] == [] and empty['applied_index'] > held['applied_index'],
                    'old reservation did not clear on committed handback')
            m.send(5, 'MOUNT')
        else:
            m.start(5, 'replacement', 'replacement')
        m.wait('replacement readback and committed return', lambda: 5 not in m.active)
        if opts.native_holder:
            require(m.heard(4, 'FS-STAGE native tidefs mounted'), 'first holder was not native')
            require(m.heard(5, 'FS-STAGE FUSE mounted'), 'successor was not FUSE')
        require(m.heard(5, 'FS-REPLACEMENT-EXACT'), 'replacement marker missing')
        for slot in VOTERS:
            m.stop(slot, cut=True)
        expected = (8 + opts.replay_cut + retry_cuts(opts) + opts.split_replay_cut
                    + combined + rotated + 3 * opts.holder_return_cut + 2 * opts.passive_status)
        require(len(m.boots) == expected, f'wrong independent boot count: {len(m.boots)}')
    if opts.repair_full_window or opts.reuse_cut:
        after = member.read_bytes()
        require(after == pre_cold_image[: repair_at] + replay_witness[2] + pre_cold_image[repair_at + BLOCK:],
                'full-window recovery changed bytes besides the missing committed root copy')
        print('cold recovery changed only the exact root sector', flush=True)
    final = check_sealed_records(opts, root)
    if replay_witness is not None:
        edit, parity, descriptor = replay_witness
        slots = root_slots(member)
        require(final == edit and slots[parity] == slots[parity + 2] == descriptor,
                'final recovery did not retain and mirror the exact replayed descriptor')
        print(f'recovered both exact copies of replayed descriptor: {hashlib.sha256(descriptor).hexdigest()}',
              flush=True)
    print(f'independent Linux VM cut, cold readback and grant handback passed: {root}')


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'kernel', 'busybox'):
        p.add_argument(name, type=lambda s: Path(s).resolve(strict=True))
    p.add_argument('output', type=lambda s: Path(s).resolve())
    edit = p.add_mutually_exclusive_group()
    edit.add_argument('--overwrite', dest='operation', action='store_const', const='overwrite')
    edit.add_argument('--resize', dest='operation', action='store_const', const='resize')
    p.set_defaults(operation='rename')
    stop = p.add_mutually_exclusive_group()
    stop.add_argument('--native-recall', choices=('drain', 'retain', 'fault'),
                      help='recall a native holder while its detached directory is still referenced')
    stop.add_argument('--native-staged-stop', action='store_true',
                      help='stop the native endpoint after kernel STAGE but before PUBLISH')
    stop.add_argument('--native-owner-loss', action='store_true',
                   help='kill the native transport with a committed rename reply in flight')
    p.add_argument('--native-holder', type=lambda s: Path(s).resolve(strict=True),
                   metavar='MODULE', help='mount the first rename holder through the pinned native VFS module')
    p.add_argument('--reply-cut', action='store_true',
                   help='drop the protected edit reply and kill that voter before its delivery')
    p.add_argument('--warm-reply-cut', action='store_true',
                   help='require the lost overwrite reply on an already-used TLS edit flow')
    p.add_argument('--directory-cursor', action='store_true',
                   help='check a held directory cursor through rename, minority and cold quorum')
    p.add_argument('--minority', action='store_true',
                   help='leave one voter alive after an acknowledged overwrite and verify refusal')
    p.add_argument('--replay-cut', action='store_true',
                   help='cut before the raw follower backup root, then before the primary during cold replay')
    p.add_argument('--replay-voter', type=int, choices=VOTERS,
                   help='choose the interrupted follower; elect a different leader first if needed')
    p.add_argument('--raw-members', action='store_true',
                   help='enroll through a Linux loop block device, then use a dedicated virtio block member per voter')
    p.add_argument('--passive-status', action='store_true',
                   help='inspect the live, minority and returned views before mounting as that same writer')
    p.add_argument('--holder-return-cut', action='store_true',
                   help="kill the unmounted holder before delivering its return and recover its checkpoint")
    p.add_argument('--provision-stdout-full', action='store_true',
                   help='lose the seed and enrollment receipts before booting the same raw members')
    p.add_argument('--seed-install-cut', action='store_true', help='also kill the raw installer while it writes payload')
    p.add_argument('--member-mib', type=int, default=8, choices=(8, 128, 512),
                   help='member capacity for the cold append measurement')
    p.add_argument('--measure-raw-frontier', action='store_true',
                   help='sample raw voter read sectors around the first successful mutation')
    p.add_argument('--expect-bounded', action='store_true',
                   help='require less than 1 MiB of member reads before service and during the first edit')
    p.add_argument('--expect-foreign-window-refusal', action='store_true',
                   help='require refusal of another voter’s intact append window')
    p.add_argument('--abandoned-frame', action='store_true',
                   help='plant an unreferenced nonzero block in the prior reservation before cold replay')
    p.add_argument('--repair-full-window', action='store_true',
                   help='require in-place cold descriptor repair with all append credit consumed')
    p.add_argument('--repeat-replay-cut', action='store_true',
                   help='exercise one extra interruption beyond the two-cut reserve')
    p.add_argument('--split-replay-cut', action='store_true',
                   help='cut the same voter on two different overwrites, the first across a seal')
    p.add_argument('--reuse-cut', action='store_true',
                   help='warm seven writes and cut before root selection on a reclaimable member')
    p.add_argument('--accel', choices=('kvm', 'tcg'), default='kvm')
    args = p.parse_args()
    if (args.native_owner_loss or args.native_staged_stop or args.native_recall) and not args.native_holder:
        p.error('native stop scenarios need --native-holder')
    if args.native_holder and (args.operation != 'rename' or args.reply_cut or args.replay_cut
                               or args.holder_return_cut or args.passive_status):
        p.error('--native-holder initially covers acknowledged rename, voter cuts and cold FUSE handback')
    if (args.measure_raw_frontier or args.abandoned_frame or args.expect_foreign_window_refusal
            or args.member_mib != 8) and not args.raw_members:
        p.error('raw frontier tests require --raw-members')
    if args.expect_bounded and not args.measure_raw_frontier:
        p.error('--expect-bounded requires --measure-raw-frontier')
    if args.measure_raw_frontier and args.reply_cut:
        p.error('counter sampling requires the acknowledgement before the leader cut')
    if args.warm_reply_cut and (not args.reply_cut or args.operation != 'overwrite'):
        p.error('--warm-reply-cut requires --reply-cut --overwrite')
    if args.directory_cursor and (not args.minority or args.operation != 'rename'
                                  or args.passive_status or args.holder_return_cut):
        p.error('--directory-cursor needs its own rename and minority scenario')
    if args.minority and (args.operation != ('rename' if args.native_holder or args.directory_cursor else 'overwrite')
                          or args.reply_cut or args.replay_cut or args.measure_raw_frontier
                          or args.native_owner_loss or args.native_staged_stop or args.native_recall):
        p.error('--minority needs its own native rename or FUSE overwrite scenario')
    if args.replay_voter and not args.replay_cut:
        p.error('--replay-voter requires --replay-cut')
    if args.replay_cut and (not args.raw_members or args.measure_raw_frontier):
        p.error('--replay-cut requires raw members without counter sampling')
    if args.replay_cut and args.reply_cut and (not args.repair_full_window or args.warm_reply_cut
                                               or args.repeat_replay_cut):
        p.error('combined cuts need --repair-full-window without --warm-reply-cut or --repeat-replay-cut')
    if args.reuse_cut and (not args.replay_cut or args.operation != 'overwrite' or args.repair_full_window
                           or args.abandoned_frame or args.member_mib != 8):
        p.error('--reuse-cut requires --raw-members --replay-cut --overwrite and its own compact size')
    if args.split_replay_cut and (args.operation != 'overwrite' or not args.repair_full_window
                                  or args.repeat_replay_cut):
        p.error('--split-replay-cut needs --overwrite --repair-full-window without --repeat-replay-cut')
    if args.repeat_replay_cut and not args.repair_full_window:
        p.error('--repeat-replay-cut requires --repair-full-window')
    if args.repair_full_window and (not args.replay_cut or args.member_mib != 8):
        p.error('--repair-full-window sets its own compact raw-member size and requires --replay-cut')
    if args.abandoned_frame and not args.replay_cut:
        p.error('--abandoned-frame requires --replay-cut')
    if args.passive_status and (args.reply_cut or args.replay_cut or args.minority or args.holder_return_cut):
        p.error('--passive-status requires its own cut scenario')
    if args.holder_return_cut and (args.reply_cut or args.replay_cut or args.minority):
        p.error('--holder-return-cut requires its own cut scenario')
    if args.provision_stdout_full and not args.raw_members:
        p.error('--provision-stdout-full requires --raw-members')
    if args.seed_install_cut and not args.raw_members:
        p.error('--seed-install-cut requires --raw-members')
    require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt'),
            'run only in an isolated mount namespace')
    os.umask(0o077)
    args.output.mkdir()
    workload(args)


if __name__ == '__main__':
    main()
