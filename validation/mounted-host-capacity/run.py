# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Disposable Linux guest only. See README for the observations, not a benchmark."""
import argparse
import array
import ctypes
import errno
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import runpy
import select
import shutil
import signal
import socket
import stat
import struct
import subprocess as sp
import sys
import tempfile
import time
import traceback


HERE = Path(__file__).resolve().parent
CLIENT = HERE / 'client.py'
FAULT = HERE.parent / 'mounted-close-member-write-failure' / 'fail.c'
LANE_GATE = HERE / 'lane_gate.c'
FUSE_OBSERVE = HERE / 'fuse_observe.c'
RUN = Path('/run/tidefs')
ADDRESS = RUN / 'host-io/register'
SYSTEM = '/usr/sbin:/usr/bin:/sbin:/bin'
CLOCK = time.monotonic
SELECTORS = (282624, 286720, 290816)
ROOT_DATASET = bytes(16)
RAW_FRAME = b'VLOSREC1\x03\x00\x01\x00\x60\x00\x00'


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def until(condition, seconds, description):
    limit = CLOCK() + seconds
    while True:
        answer = condition()
        if answer:
            return answer
        require(CLOCK() < limit, 'deadline: ' + description)
        time.sleep(.015)


def digest(file):
    with file.open('rb') as src:
        return hashlib.file_digest(src, 'sha256').hexdigest()


def read_at(member, offset, length):
    with member.open('rb') as binary:
        value = os.pread(binary.fileno(), length, offset)
    require(len(value) == length, 'short disposable member read')
    return value


def selectors(member):
    return tuple(read_at(member, at, 216) for at in SELECTORS)


def u64(raw, offset):
    return struct.unpack_from('<Q', raw, offset)[0]


def root_refs(member, choice):
    return root_at_receipt(member, u64(choice, 8))


def root_at_receipt(member, birth):
    # Structural witness only. The fresh importer authenticates the selected
    # Pool and dataset roots for the cold byte comparison.
    root = receipt = None
    with member.open('rb') as binary, mmap.mmap(binary.fileno(), 0, access=mmap.ACCESS_READ) as media:
        at = 294912
        while (at := media.find(RAW_FRAME, at)) != -1:
            h = media[at:at + 96]
            if len(h) != 96:
                break
            seq, length = struct.unpack_from('<2Q', h, 16)
            if seq in (birth - 1, birth) and 8 <= length <= (512 << 10):
                end = at + 96 + length
                if media[end:end + 8] == b'VLOSEND2' and media[end + 16:end + 24] == b'VLOSINT4':
                    payload = media[at + 96:end]
                    if seq == birth - 1 and payload.startswith(b'TFSPOOL1'):
                        require(root is None, 'duplicate canonical root birth')
                        root = (end + 128, h[56:88], payload)
                    elif (seq == birth and h[15] in (1, 2) and h[56:64] == b'TFSPRCPT'
                          and payload[:8] in (b'TFSPRC2\0', b'TFSPRC3\0')):
                        require(receipt is None, 'duplicate canonical receipt birth')
                        receipt = (at, payload[8:40], u64(h, 48), u64(payload, 48))
            at += len(RAW_FRAME)
    require(root is not None and receipt is not None and root[:2] == receipt[:2],
            'selector does not identify a contiguous Pool root and receipt')
    body = root[2]
    version = struct.unpack_from('<H', body, 8)[0]
    catalog, props, roots, cursors, frontiers = struct.unpack_from('<5I', body, 18)
    require(version in (2, 3) and body[38] == 0 and roots == 2 and not cursors and frontiers == 1,
            'unexpected singleton root roster')
    indexes = struct.unpack_from('<I', body, 39)[0] if version == 3 else 0
    start = (43 if version == 3 else 39) + catalog + props
    rows = {body[at:at + 16]: body[at + 16:at + 97] for at in range(start, start + roots * 97, 97)}
    start += roots * 97 + frontiers * 24
    require(len(rows) == roots and ROOT_DATASET in rows and len(body) == start + indexes * 48 + 32,
            'invalid typed dataset rows or reclaim indexes')
    queues = {body[at:at + 16]: body[at + 16:at + 48] for at in range(start, start + indexes * 48, 48)}
    require(len(queues) == indexes and queues.keys() <= rows.keys(), 'invalid dataset queue references')
    return u64(body, 10), receipt[2], receipt[3], rows, queues


def require_reclaim(birth, previous, current):
    old_gen, _, _, old_roots, old_queues = previous
    gen, parent, _, roots, queues = current
    require(gen == old_gen + 1 and parent == birth and roots == old_roots and queues != old_queues,
            'unrelated dataset change or missing predecessor in idle reclaim window')


def same_or_reclaim(member, prior, current):
    if current == prior:
        return
    # Idle reclaim can publish a queue-only successor independently of a
    # clean FSYNC. No other change, history search or skipped parent qualifies.
    require(u64(current, 0) == u64(prior, 0) + 1, 'skipped selector in idle reclaim window')
    require_reclaim(u64(prior, 8), root_refs(member, prior), root_refs(member, current))


def install_receipt_generations(image):
    # Independent WRITE contains the original data/receipt pairs, with
    # optional aligned zero gaps. Do not scan outside the trapped syscall.
    generations = []
    at = 0
    while (at := image.find(RAW_FRAME, at)) != -1:
        header = image[at:at + 96]
        require(len(header) == 96, 'truncated original install frame')
        end = at + 96 + u64(header, 24)
        require(end + 128 <= len(image) and image[end:end + 8] == b'VLOSEND2' and
                image[end + 16:end + 24] == b'VLOSINT4', 'invalid original install frame')
        if header[56:64] == b'TFSPRCPT':
            wire = image[at + 96:end]
            require(len(wire) >= 56 and wire[:8] in (b'TFSPRC2\0', b'TFSPRC3\0'),
                    'missing versioned receipt in original install')
            generations.append(u64(wire, 48))
        at = end + 128
    require(generations and min(generations) > 0 and generations == sorted(set(generations)),
            'no distinct funded placement generations in original install')
    return generations


def tasks(pid):
    out = {}
    for t in Path(f'/proc/{pid}/task').iterdir():
        try:
            row = {k: int(v) for k, v in (line.split(':') for line in (t / 'io').read_text().splitlines())}
            out[t.name] = dict(comm=(t / 'comm').read_text().strip(), io=row,
                               wait=(t / 'wchan').read_text().strip(),
                               affinity=sorted(os.sched_getaffinity(int(t.name))))
        except (FileNotFoundError, ProcessLookupError):
            continue
    return out


def mount_type(path):
    # Never stat a possibly wedged FUSE inode in the controller.
    for line in Path('/proc/self/mountinfo').read_text().splitlines():
        if line.split()[4] == str(path):
            kind, source = line.split(' - ', 1)[1].split()[:2]
            return kind, source
    return None


class Handle:
    def __init__(self, case, pool, name, access):
        self.case = case
        self.label = f'{pool}.{name}.{access}'
        self.proc = case.spawn(self.label, case.client('open', pool, name, access), pipe=True)
        self.buffer = b''
        self.command = None
        self.ino = self.event('open', 4)['ino']

    def event(self, expected, timeout):
        deadline = CLOCK() + timeout
        fd = self.proc.stdout.fileno()
        while b'\n' not in self.buffer:
            require(select.select([fd], [], [], max(0, deadline - CLOCK()))[0],
                    f'{self.label} {self.command} waiting for {expected}')
            data = os.read(fd, 8192)
            require(data, f'{self.label} unexpected EOF; see client log')
            self.buffer += data
        line, self.buffer = self.buffer.split(b'\n', 1)
        data = json.loads(line)
        self.case.record('client', handle=self.label, result=data)
        require(data['event'] == expected and data.get('command') == self.command,
                f'{self.label}: expected {expected} for {self.command}, got {data}')
        return data

    def begin(self, cmd):
        require(self.command is None, 'duplicate command')
        self.command = cmd
        self.proc.stdin.write((cmd + '\n').encode())
        self.proc.stdin.flush()
        self.event('issuing', 2)
        return self

    def blocked(self):
        require(self.command is not None and self.proc.poll() is None
                and not self.buffer and not select.select([self.proc.stdout], [], [], 0)[0],
                f'{self.label} {self.command} returned before release')

    def complete(self, timeout=3, errors=()):
        data = self.event('error' if errors else 'ok', timeout)
        if errors:
            require(data['errno'] in errors, f'unexpected refusal: {data}')
        if errors or self.command == 'close':
            require(self.proc.wait(timeout=2) == 0, 'client did not terminate')
        self.command = None
        return data

    def do(self, cmd, timeout=3):
        return self.begin(cmd).complete(timeout)


class WorkerGate:
    def __init__(self, trial, lane, mode, *targets):
        self.trial = trial
        self.label = lane + '-gate'
        self.tids = {int(tid) for tid in trial.worker_ids(lane)}
        require(len(self.tids) == trial.width, 'wrong width for ' + lane)
        self.proc = trial.spawn(self.label, [trial.work / 'lane-gate', mode,
                            str(trial.provider.pid), str(trial.width),
                            *map(str, sorted(self.tids)), *targets], pipe=True)
        self.buffer = b''
        self.stopped = set()
        self.event(b'READY', 4)

    def event(self, expected, timeout):
        deadline = CLOCK() + timeout
        while b'\n' not in self.buffer:
            require(select.select([self.proc.stdout], [], [], max(0, deadline - CLOCK()))[0],
                    f'{self.label}: no {expected.decode()} syscall witness')
            data = os.read(self.proc.stdout.fileno(), 4096)
            require(data, f'{self.label}: tracer stopped; see stderr')
            self.buffer += data
        line, self.buffer = self.buffer.split(b'\n', 1)
        self.trial.record('syscall-gate', lane=self.label, detail=line.decode())
        fields = line.split()
        require(fields and fields[0] == expected, f'{self.label}: unexpected gate event {line!r}')
        return fields[1:]

    def arrived(self, target=0):
        index, tid, fd, nr, offset, length = map(int, self.event(b'HELD', 6))
        require(index == target and tid in self.tids and tid not in self.stopped and fd >= 0 and nr > 0,
                f'{self.label}: wrong selected syscall')
        self.stopped.add(tid)
        return offset, length

    def still_held(self):
        require(self.proc.poll() is None and self.trial.provider.poll() is None and self.stopped,
                f'{self.label}: provider lost before release')
        for tid in self.stopped:
            state = Path(f'/proc/{self.trial.provider.pid}/task/{tid}/status').read_text()
            require(re.search(r'^State:\s+t\b', state, re.MULTILINE),
                    f'{self.label}: worker {tid} was not still in its trace stop')

    def no_arrival(self, seconds):
        require(not self.buffer and not select.select([self.proc.stdout], [], [], seconds)[0],
                f'{self.label}: second worker entered a member syscall with all slots held')

    def release(self):
        self.still_held()
        self.proc.stdin.write(b'R')
        self.proc.stdin.flush()
        self.event(b'RELEASED', 4)
        require(self.proc.wait(timeout=2) == 0, f'{self.label}: no clean detach')

    def continue_to_prepare(self):
        self.still_held()
        self.proc.stdin.write(b'P')
        self.proc.stdin.flush()
        self.stopped.clear()
        self.arrived(0)

    def continue_to_full_sync(self):
        self.still_held()
        self.proc.stdin.write(b'C')
        self.proc.stdin.flush()
        self.stopped.clear()
        self.arrived(1)


class Trial:
    def __init__(self, args, case, width, directory):
        self.ctl, self.case, self.width, self.work = args.ctl, case, width, directory
        self.log = (directory / 'events.jsonl').open('x')
        self.seq = 0
        self.processes = []
        self.owners = {}
        self.gate = directory / 'arrived'
        self.release = directory / 'release'
        self.runtime = directory / 'runtime' / RUN.name
        self.runtime.mkdir(parents=True)
        self.names = {k: f'capacity-{directory.name}-{k}' for k in 'ab'}
        self.members = {k: directory / f'{k}.img' for k in 'ab'}
        self.mounts = {k: directory / f'mnt-{k}' for k in 'ab'}
        self.slot_case = case in ('auto-slots', 'explicit-slots', 'primitive-slots')
        self.same_install = case in ('same-fsync-cut', 'same-fsync-rejoin', 'same-fsync-ordered', 'same-fsync-reverse', 'same-fsync-loss')
        self.sibling_case = case in ('sibling-fsync-cut', 'sibling-fsync-rejoin') or self.same_install
        self.ro_sibling_case = case == 'ro-sibling-held'
        self.wb_case = case == 'writeback-native'
        self.atime_policy = {'read-atime-relatime': 'relatime', 'read-atime-strict': 'strictatime',
                             'read-atime-noatime': 'noatime', 'read-atime-wb': 'relatime'}.get(case)
        self.atime_wb = case == 'read-atime-wb'
        self.trace_fuse = self.same_install or self.ro_sibling_case or self.wb_case or self.atime_policy is not None
        self.reclaim_case = case in ('reclaim', 'reclaim-live', 'reclaim-reuse')
        self.single_pool = self.sibling_case or self.trace_fuse or self.reclaim_case
        self.roots = 'a' if self.single_pool else 'ab'
        self.lane_case = self.slot_case or self.single_pool or case in (
            'read-cold', 'read-hot', 'write', 'read-vs-write', 'sync-vs-input')
        self.host_cpus = sorted(os.sched_getaffinity(0))[:4]
        if self.lane_case:
            self.mounts['c'] = directory / 'mnt-a-child'
        for path in self.mounts.values():
            path.mkdir()
        self.env = dict(PATH=SYSTEM, LC_ALL='C', HOME=str(directory), TMPDIR=str(directory),
                        TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=os.urandom(32).hex())
        self.fuse_trace = directory / 'fuse-headers.log'
        self.original = None
        self.provider = None
        self.barriers = set()
        self.bound = False

    def record(self, event, **info):
        print(json.dumps(dict(event=event, at=time.monotonic_ns(), **info), default=str),
              file=self.log, flush=True)

    def spawn(self, label, cmd, *, pipe=False, env=None, executable=None):
        self.seq += 1
        stem = self.work / f'{self.seq:03d}-{label}'
        self.record('exec', cmd=cmd, label=stem.name)
        with stem.with_suffix(stem.suffix + '.log').open('xb') as log:
            proc = sp.Popen(cmd, executable=executable, cwd=self.work, env=env or self.env,
                            stdin=sp.PIPE if pipe else sp.DEVNULL, stdout=sp.PIPE if pipe else log,
                            stderr=log, start_new_session=True)
        self.processes.append((label, proc))
        return proc

    def run(self, label, cmd, timeout=20):
        p = self.spawn(label, cmd)
        rc = p.wait(timeout=timeout)
        self.record('exit', label=label, rc=rc)
        require(rc == 0, f'{label} exited {rc}')

    def client(self, op, k, *args):
        return [sys.executable, '-I', '-B', CLIENT, op, self.mounts[k], k, *args]

    def ctl_cmd(self, action, k, *args):
        return [self.ctl, 'pool', action, self.names[k], *args]

    def start_peer(self, injected):
        env = self.env.copy()
        if injected:
            env.update(LD_PRELOAD=str(self.work / 'fail.so'), S8_FAULT_MEMBER=str(self.members['a']),
                       S8_FAULT_STAGE='hold-close', S8_ARRIVED=str(self.gate), S8_RELEASE=str(self.release))
        # Only the disposable provider child changes its allowed CPU set. Never
        # bind a product thread. The actual width is measured, not inferred.
        stub = ('import os,sys; os.sched_setaffinity(0, set(map(int,sys.argv[2:]))); '
                'os.execve(sys.argv[1],["tidefs-io"],dict(os.environ))')
        cpus = sorted(os.sched_getaffinity(0))[:2 * self.width]
        require(len(cpus) == 2 * self.width, 'not enough guest CPUs for requested provider width')
        # Do not preload into the interpreter: install the shim only at exec.
        args = [sys.executable, '-I', '-B', '-c', stub.replace('dict(os.environ)',
                'dict(os.environ, LD_PRELOAD=os.environ["CAPACITY_SHIM"])' if injected else 'dict(os.environ)'),
                self.ctl, *map(str, cpus)]
        if injected:
            env['CAPACITY_SHIM'] = env.pop('LD_PRELOAD')
        self.provider = self.spawn('provider' if injected else 'recovery-provider', args, env=env)
        def registered():
            require(self.provider.poll() is None, 'provider exited before registration')
            if not ADDRESS.is_socket() or not Path(f'/proc/{self.provider.pid}/exe').samefile(self.ctl):
                return False
            # The socket can exist before every worker has set its thread
            # name. Require one complete snapshot inside the same deadline.
            snapshot = tasks(self.provider.pid)
            for lane in ('Barrier', 'Read', 'Write', 'WriteInput'):
                name = ('tidefs-' + lane)[:15]
                count = sum(t['comm'] == name for t in snapshot.values())
                require(count <= self.width, 'excess host workers: ' + lane)
                if count < self.width:
                    return False
            return snapshot
        ready = until(registered, 5, 'provider registration or wrong available_parallelism')
        self.barriers = self.worker_ids('Barrier')
        self.record('provider', pid=self.provider.pid, tasks=ready, cpus=cpus)

    def worker_ids(self, lane):
        comm = ('tidefs-' + lane)[:15]
        return {tid for tid, t in tasks(self.provider.pid).items() if t['comm'] == comm}

    def import_cmd(self, k, mount, ro=False):
        return self.ctl_cmd('import', k, '--foreground', '--mountpoint', mount,
                            *(['--options', self.atime_policy or 'noatime'] if self.lane_case else []),
                            *(['--read-only'] if ro else []), '--devices', self.members[k])

    def mount(self, k, phase):
        path = self.mounts[k]
        require(mount_type(path) is None, 'mountpoint occupied')
        cmd = self.import_cmd(k, path, phase == 'cold')
        if self.slot_case:
            # Keep the owners' CPU view constant. At width one the provider
            # sees only the nested two-CPU view of the automatic roster.
            cmd = ['taskset', '-c', ','.join(map(str, self.host_cpus)), *cmd]
            if self.case == 'explicit-slots':
                cmd += ['--active-worker-limit', '2']
        env = self.env
        if (self.wb_case or self.atime_wb) and phase == 'exercise':
            cmd += ['--writeback-cache']
        if self.trace_fuse and phase == 'exercise':
            self.fuse_trace.touch(mode=0o600, exist_ok=False)
            env = dict(env, LD_PRELOAD=str(self.work / 'fuse-observe.so'),
                       CAPACITY_FUSE_LOG=str(self.fuse_trace))
        owner = self.spawn(f'{phase}-{k}', cmd, env=env)
        self.owners[k] = owner
        def present():
            require(owner.poll() is None, f'owner {k} exited during {phase}')
            return mount_type(path) == ('fuse', 'tidefs')
        until(present, 30, f'{phase} import {k}')
        require(Path(f'/proc/{owner.pid}/exe').samefile(self.ctl), 'wrong owner executable')
        if phase != 'cold':
            # Linux can publish the mount before the live owner serves its
            # control socket. Only the initial registration gap is retryable.
            until(lambda: self.status(k, starting=True), 3, f'owner ready {k}')
        else:
            entry = next(line for line in Path('/proc/self/mountinfo').read_text().splitlines()
                         if line.split()[4] == str(path))
            require('ro' in entry.split()[5].split(','), 'not read-only recovery')

    def export(self, k):
        self.run('export-' + k, self.ctl_cmd('export', k), 30)
        require(self.owners[k].wait(timeout=8) == 0 and not mount_type(self.mounts[k]), 'unclean export')

    def mount_child(self, create=False, *, ro=False):
        path = self.mounts['c']
        child = self.names['a'] + '/child'
        owner = self.owners['a']
        require(mount_type(path) is None and owner.poll() is None, 'child needs live Pool A owner')
        if create:
            self.run('create-a-child', [self.ctl, 'dataset', 'create', 'filesystem', child, '--no-mount'])
        # Attached carriers default to noatime. `fs mount` takes only the
        # read-only flag; '--options' belongs to the Pool import command.
        self.run('mount-a-child', [self.ctl, 'fs', 'mount', child, path, *(['--read-only'] if ro else [])])
        until(lambda: mount_type(path) == ('fuse', 'tidefs'), 5, 'child mount not ready')
        if ro:
            fields = next(line.split() for line in Path('/proc/self/mountinfo').read_text().splitlines()
                          if line.split()[4] == str(path))
            require('ro' in fields[5].split(','), 'child carrier is not read-only')
        self.record('child-mounted', dataset=child, path=path, pool_owner=owner.pid, read_only=ro)

    def permit_ro_syncfs_delivery(self):
        # sync_filesystem() skips a read-only superblock, even with FUSE
        # SYNCFS negotiated. Keep the actual client mount read-only and the
        # adapter created with --read-only. Reconfigure only the disposable
        # superblock through a private, temporary administrative bind.
        child = self.mounts['c']
        alias = self.work / 'syncfs-admin-bind'
        alias.mkdir()
        self.run('syncfs-admin-bind', ['mount', '--bind', child, alias])
        try:
            # Use MS_REMOUNT without MS_BIND, irrespective of how a mount
            # utility would merge flags from the bind's mount table entry.
            ms_remount = 32
            libc = ctypes.CDLL(None, use_errno=True)
            rc = libc.mount(None, os.fsencode(alias), None, ctypes.c_ulong(ms_remount), None)
            if rc != 0:
                error = ctypes.get_errno()
                raise OSError(error, os.strerror(error), str(alias))
        finally:
            self.run('syncfs-admin-unbind', ['umount', '--', alias])
        line = next(line for line in Path('/proc/self/mountinfo').read_text().splitlines()
                    if line.split()[4] == str(child))
        mounted, superblock = line.split(' - ')
        require('ro' in mounted.split()[5].split(',') and 'rw' in superblock.split()[2].split(','),
                'named child must have a read-only client mount on a syncfs-capable superblock')
        require(os.stat(child).st_dev != os.stat(self.mounts['a']).st_dev,
                'named child is not an independent FUSE superblock')
        self.record('ro-sibling-mount', mountinfo=line)

    def fuse_events(self, offset):
        with self.fuse_trace.open('rb') as stream:
            stream.seek(offset)
            complete, _, _ = stream.read().rpartition(b'\n')
        for line in complete.splitlines():
            direction, *fields = line.split()
            yield (direction, *map(int, fields))

    def fuse_ack(self, offset, opcode, *, pid=None, fd=None):
        def find():
            requests, replies = {}, {}
            for direction, chan, unique, value, caller, _, _, _ in self.fuse_events(offset):
                key = (chan, unique)
                if direction == b'Q' and value == opcode and (fd is None or chan == fd):
                    if pid is None or caller == pid:
                        requests[key] = caller
                elif direction == b'A':
                    replies[key] = value
            match = requests.keys() & replies.keys()
            require(len(match) <= 1, f'ambiguous FUSE opcode {opcode} after command start')
            if match:
                key, = match
                require(replies[key] == 0, f'FUSE opcode {opcode} returned {replies[key]}')
                return key
            return None
        chan, unique = until(find, 2, f'no successful real FUSE opcode {opcode} before release')
        self.record('fuse-ack', opcode=opcode, channel=chan, unique=unique, client_pid=pid)
        return chan

    def status(self, k, lost=False, *, full=False, starting=False):
        owner = self.owners[k]
        # Status is explicitly a try-lock observation. Stay within the same
        # 3s total deadline, recording each refusal. Never retry a mutation.
        deadline = CLOCK() + 3
        while True:
            p = self.spawn('status-' + k, self.ctl_cmd('status', k, '--json'), pipe=True)
            raw, _ = p.communicate(timeout=max(0, deadline - CLOCK()))
            self.record('status', pool=k, rc=p.returncode, stdout=raw.decode(errors='replace'))
            if p.returncode == 0:
                break
            refusal = json.loads(raw)
            require(p.returncode == 1 and owner.poll() is None, 'status unavailable')
            if starting and 'no live owner manifest for pool' in refusal.get('error', ''):
                return None
            require(refusal.get('kind') == 'owner_busy' and CLOCK() < deadline, 'status unavailable')
            time.sleep(.005)
        row = json.loads(raw)
        require(owner.poll() is None and row['pid'] == owner.pid and row['mountpoint'] == str(self.mounts[k]),
                'status not served by selected owner')
        host = row['host_io']
        require(host['provider_pid'] == self.provider.pid and host['lost'] is lost, 'wrong peer or custody')
        if not lost:
            require(self.provider.poll() is None and self.worker_ids('Barrier') == self.barriers,
                    'shared provider changed worker family')
        for lane in ('barrier', 'read', 'write_input', 'write'):
            activity = host['lanes'][lane]
            require(0 <= activity['held'] <= activity['slots'] and activity['terminal'] >= 0,
                    'invalid per-import charge')
        require(host['lanes']['barrier']['slots'] == 1, 'expected one protected port per owner')
        return row if full else host

    def gate_open(self):
        require(not self.release.exists() and self.gate.exists() and self.provider.poll() is None,
                'member gate no longer active')

    def sample_hold(self, blocked):
        a = self.status('a')
        self.gate_open()
        blocked.blocked()
        require(a['lanes']['barrier']['held'] == 1 and not a['selecting'], 'not the ordinary close gate')
        return a

    @staticmethod
    def advanced(old, new, *lanes):
        for lane in lanes:
            require(new['lanes'][lane]['terminal'] > old['lanes'][lane]['terminal'],
                    'no terminal service activity: ' + lane)

    def io(self, name, field):
        tasks_now = tasks(self.provider.pid)
        tids = self.worker_ids(name)
        require(tids, 'missing service lane: ' + name)
        return sum(tasks_now[tid]['io'][field] for tid in tids)

    def unmount(self, k):
        path = self.mounts[k]
        if mount_type(path) is not None:
            require(mount_type(path) == ('fuse', 'tidefs'), 'unexpected mount source')
            self.run('unmount-' + k, ['umount', '--', path], 5)
            require(mount_type(path) is None, 'stale mount')

    def kill_owner(self, k, *, blocked=None):
        proc = self.owners[k]
        require(proc.poll() is None, 'owner disappeared')
        proc.kill()
        require(proc.wait(timeout=4) == -signal.SIGKILL, 'owner did not die from test cut')
        self.record('owner-cut', pool=k, pid=proc.pid)
        if blocked is not None:
            blocked.complete(4, errors=(errno.ENOTCONN, errno.ECONNABORTED))
        pools = ('a', 'c') if k == 'a' and self.lane_case else (k,)
        for label, client in self.processes:
            if label.split('.', 1)[0] in pools and client.poll() is None:
                client.kill()
                client.wait(timeout=4)
        if k == 'a' and self.lane_case:
            self.unmount('c')
        self.unmount(k)

    def kill_service(self):
        require(self.provider.poll() is None, 'provider died early')
        self.provider.kill()
        require(self.provider.wait(timeout=3) == -signal.SIGKILL, 'wrong provider death')
        self.record('provider-cut', pid=self.provider.pid)

    def snapshot(self, reason):
        self.record('snapshot', reason=reason, gate=self.gate.exists(), released=self.release.exists(),
                    mounts=Path('/proc/self/mountinfo').read_text(),
                    locks=Path('/proc/locks').read_text())
        for name, child in self.processes:
            if child.poll() is not None:
                continue
            try:
                root = Path(f'/proc/{child.pid}')
                links = {}
                for fd in (root / 'fd').iterdir():
                    try:
                        links[fd.name] = os.readlink(fd)
                    except FileNotFoundError:
                        continue
                self.record('live', process=name, pid=child.pid, tasks=tasks(child.pid), fds=links)
            except OSError as exc:
                self.record('snapshot-unavailable', process=name, error=str(exc))

    def claim(self, held):
        # Do not keep a descriptor open between observations. Probe with
        # an independent description, never unlock the delegated one.
        paths = [p for p in self.runtime.rglob('*') if re.fullmatch('[a-f0-9]{32}', p.name)
                 and stat.S_ISREG(p.lstat().st_mode)]
        matching = []
        for path in paths:
            with path.open('rb') as fd:
                st = os.fstat(fd.fileno())
                identity = (st.st_dev, st.st_ino)
                if self.original is not None and identity != self.original:
                    continue
                if self.original is None:
                    links = set()
                    for entry in Path(f'/proc/{self.provider.pid}/fd').iterdir():
                        try:
                            meta = entry.stat()
                            links.add((meta.st_dev, meta.st_ino))
                        except FileNotFoundError:
                            continue
                    if identity not in links:
                        continue
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    locked = True
                else:
                    locked = False
                    fcntl.flock(fd, fcntl.LOCK_UN)
                self.record('custody', path=path, identity=identity, locked=locked)
                require(locked == held, 'wrong exact import record lock state')
                matching.append(identity)
        require(len(matching) == 1, 'cannot identify unique delegated import description')
        self.original = matching[0]

    def refuse_reimport(self):
        path = self.work / 'contender'
        path.mkdir()
        p = self.spawn('contender', self.import_cmd('a', path), pipe=True)
        result, _ = p.communicate(timeout=4)
        diagnostic = result + next(self.work.glob('*-contender.log')).read_bytes()
        self.record('contender', rc=p.returncode, output=diagnostic.decode(errors='replace'))
        require(p.returncode > 0 and not mount_type(path), 'contender acquired held import')
        require(b'still has delegated member I/O in flight' in diagnostic, 'unrelated import refusal')
        self.gate_open()
        self.claim(True)

    def release_gate(self):
        self.gate_open()
        self.record('release')
        self.release.touch(exist_ok=False)

    def fail_service(self, older, peer, late):
        # Do not release first: neither held operation has a terminal receipt.
        self.kill_service()
        for h in (older, peer):
            h.complete(6, errors=(errno.EIO,))
        for k in 'ab':
            self.status(k, lost=True)
            late[k].begin('sync').complete(4, errors=(errno.EIO,))
            self.status(k, lost=True)
        # A periodic refill check must not turn disconnect into implicit
        # unmount; require both control sockets through another poll.
        time.sleep(.6)
        for k in 'ab':
            self.status(k, lost=True)
        self.record('both-fenced')
        for k in 'ab':
            self.kill_owner(k)
        self.claim(False)
        return {'a': (), 'b': ()}

    def owner_cut(self, older, peer):
        self.kill_owner('a')
        self.gate_open()
        self.claim(True)
        self.refuse_reimport()
        # The independent sibling must not inherit A's stale import record.
        self.status('b')
        self.release_gate()
        until(lambda: not self.lent(), 5, 'provider did not return dead owner claim')
        self.claim(False)
        self.kill_owner('b')
        return {'a': (), 'b': ('older', 'younger')}

    def lent(self):
        require(self.provider.poll() is None, 'release inferred from provider death')
        for f in Path(f'/proc/{self.provider.pid}/fd').iterdir():
            try:
                meta = f.stat()
            except FileNotFoundError:
                continue
            if (meta.st_dev, meta.st_ino) == self.original:
                return True
        return False

    def exercise(self):
        a = Handle(self, 'a', 'older', 'writer')
        b = Handle(self, 'b', 'older', 'writer')
        writer = {k: Handle(self, k, 'younger', 'writer') for k in 'ab'}
        readers = {k: Handle(self, k, 'cold', 'reader') for k in 'ab'}
        observers = {k: Handle(self, k, 'younger', 'reader') for k in 'ab'}
        sync = {k: Handle(self, k, 'older', 'reader') for k in 'ab'}
        original = {k: self.status(k) for k in 'ab'}
        require(self.owners['a'].pid != self.owners['b'].pid, 'not distinct imports')
        a.do('write')
        a.begin('close')
        until(self.gate.exists, 5, 'A never reached service barrier')
        start = CLOCK()
        first = self.sample_hold(a)
        self.advanced(original['a'], first, 'write_input')
        require(not self.status('b')['lanes']['barrier']['held'], 'B started with borrowed port')
        self.claim(True)
        # Per-owner terminal events include failures. Pair them with bytes
        # returned through real FUSE and provider task accounting, not elapsed
        # time or user/kernel cache assumptions.
        for k in 'ab':
            before = self.status(k)
            # Linux need not report splice input under /proc/.../io rchar.
            # Witness the exact member FD and a live, blocked FUSE reader.
            gate = WorkerGate(self, 'Read', 'r', self.members[k])
            readers[k].begin('base')
            _, length = gate.arrived()
            require(length > 0, 'empty host READ')
            readers[k].blocked()
            self.sample_hold(a)
            gate.release()
            readers[k].complete()
            after_read = self.status(k)
            self.advanced(before, after_read, 'read')
            require(after_read['lanes']['read']['member_terminal'] > before['lanes']['read']['member_terminal'],
                    'no member READ terminal on selected import')
            writer[k].do('write')
            observers[k].do('new')
            self.advanced(after_read, self.status(k), 'write_input')
            self.sample_hold(a)
        # B's own operation targets a different file than the open younger
        # writer. Exercise close and file fsync separately, not sync(2).
        before = self.status('b')
        b.do('write')
        sibling = b.begin('sync' if self.case in ('sync', 'owner-cut') else 'close')
        if self.width == 1:
            def queued():
                sibling.blocked()
                self.gate_open()
                snapshot = self.status('b')
                return snapshot if snapshot['lanes']['barrier']['held'] == 1 else None
            queued_at = until(queued, 4, 'sibling did not reserve a real barrier')
            time.sleep(.15)
            still = queued()
            require(still and still['lanes']['barrier']['terminal'] == queued_at['lanes']['barrier']['terminal'],
                    'single protected worker bypassed')
            sibling.blocked()
        else:
            sibling.complete(5)
            self.advanced(before, self.status('b'), 'barrier')
        end = self.sample_hold(a)
        require(end['lanes']['barrier']['terminal'] == first['lanes']['barrier']['terminal'],
                'held port recycled before gate opened')
        self.snapshot('before disposition')
        require(CLOCK() - start < 16, 'gate safety margin exhausted')
        if self.case == 'service-cut':
            return self.fail_service(a, sibling, writer)
        if self.case == 'owner-cut':
            # Acknowledging B/older cannot spend B/younger just because
            # its WRITE arrived first. Require both versions to survive
            # their own sync, but not a subsequent unsynced overwrite.
            member = self.members['b']
            fixture = runpy.run_path(str(CLIENT))['contents']
            with member.open('rb') as binary, mmap.mmap(binary.fileno(), 0, access=mmap.ACCESS_READ) as media:
                require(media.find(fixture('b', 'older', 'new')) >= 0 and
                        media.find(fixture('b', 'younger', 'new')) == -1,
                        'independent file sync did not isolate the requested install')
            writer['b'].do('sync', 6)
            self.sample_hold(a)
            writer['b'].do('revert')
            observers['b'].do('base')
            self.sample_hold(a)
            return self.owner_cut(a, sibling)
        self.release_gate()
        a.complete(5)
        if self.width == 1:
            sibling.complete(5)
        for k in 'ab':
            sync[k].do('sync', 6)
            writer[k].do('sync', 6)
            after = self.status(k)
            self.advanced(original[k], after, 'barrier')
            require(not after['lanes']['barrier']['held'], 'barrier charge leaked')
        # Do not allow export or handle teardown to rescue an acknowledgement.
        for k in 'ab':
            self.kill_owner(k)
        return {k: ('older', 'younger') for k in 'ab'}

    @staticmethod
    def terminal(status, lane, field=None):
        # A writer may have captured its authenticated predecessor without
        # posting a single byte of its new body. Count only real installs.
        if field is None:
            field = 'install_terminal' if lane == 'write' else 'terminal'
        value = status['lanes'][lane][field]
        require(type(value) is int and value >= 0, f'invalid {lane}.{field} count')
        return value

    def wait_port(self, k, lane, before, client, *, selecting=False, installing=False):
        def queued():
            client.blocked()
            row = self.status(k)
            require(self.terminal(row, lane) == self.terminal(before, lane),
                    f'{k}.{lane} completed ahead of its controlled release')
            return (row['lanes'][lane]['held'] > 0 and (not selecting or row['selecting'])
                    and (not installing or row['installing'] and not row['selecting']))
        until(queued, 4, f'{k}.{lane} did not post while the lane was occupied')

    def read_route(self, old, new, hot):
        field = 'window_terminal' if hot else 'member_terminal'
        require(self.terminal(new, 'read', field) > self.terminal(old, 'read', field),
                f'read did not complete on {field}')
        if hot:
            require(self.terminal(new, 'read', 'member_terminal') ==
                    self.terminal(old, 'read', 'member_terminal'), 'hot request re-read member')

    def adapter_hits(self, k):
        p = self.spawn('cache-activity-' + k,
                       self.ctl_cmd('status', k, '--cache-activity-only', '--json'), pipe=True)
        raw, _ = p.communicate(timeout=3)
        self.record('cache-activity', pool=k, rc=p.returncode, stdout=raw.decode(errors='replace'))
        require(p.returncode == 0, 'cache activity unavailable')
        row = json.loads(raw)
        require(row['activity_only'] and row['source_classification'] == 'source:live-owner',
                'cache activity not from selected live import')
        return row['mounted_read_cache']['activity']['hits']

    def exercise_read_lane(self):
        hot = self.case == 'read-hot'
        # A normal child attachment does not opt into the root's buffered
        # payload retention policy. Exercise it as the cold READ carrier.
        a = Handle(self, 'a' if hot else 'c', 'cold', 'reader')
        b = Handle(self, 'b', 'cold', 'reader')
        late = Handle(self, 'b', 'control', 'writer')
        if hot:
            for pool, handle in (('a', a), ('b', b)):
                old = self.status(pool)
                handle.do('base', 6)
                new = self.status(pool)
                self.read_route(old, new, False)
                require(self.terminal(new, 'read', 'member_terminal') ==
                        self.terminal(old, 'read', 'member_terminal') + 1,
                        'a one-leaf cold file required multiple READ turns')
            fixture = runpy.run_path(str(CLIENT))['contents']
            hits = {k: self.adapter_hits(k) for k in 'ab'}
            gate = WorkerGate(self, 'Read', 'h', fixture('a', 'cold', 'base')[:32].hex())
        else:
            gate = WorkerGate(self, 'Read', 'r', self.members['a'])
        cmd = 'refault-base' if hot else 'base'
        old_a, old_b = self.status('a'), self.status('b')
        a.begin(cmd)
        gate.arrived()
        self.wait_port('a', 'read', old_a, a)
        b.begin(cmd)
        if self.width == 1:
            self.wait_port('b', 'read', old_b, b)
        else:
            b.complete(6)
            self.read_route(old_b, self.status('b'), hot)
        # Same peer, separate WRITE_INPUT workers. This is ingress, not a
        # claim about member Install or a durable acknowledgement.
        old_input = self.status('b')
        late.do('write', 5)
        self.advanced(old_input, self.status('b'), 'write_input')
        gate.still_held()
        self.wait_port('a', 'read', old_a, a)
        if self.width == 1:
            self.wait_port('b', 'read', old_b, b)
        self.snapshot('READ held with peer demand and independent input')
        gate.release()
        a.complete(6)
        self.read_route(old_a, self.status('a'), hot)
        if self.width == 1:
            b.complete(6)
            self.read_route(old_b, self.status('b'), hot)
        if hot:
            for pool in 'ab':
                require(self.adapter_hits(pool) > hits[pool], 'window did not come from adapter cache')
        late.do('sync', 8)
        late.do('close')
        a.do('close')
        b.do('close')
        return {'a': (), 'b': ('control',), 'c': ()}

    def exercise_sync_vs_input(self):
        # B was accepted first but its explicit durability request enters
        # through the same FUSE session *after* A's non-sync input post.
        first = Handle(self, 'a', 'younger', 'writer')
        covered = Handle(self, 'a', 'control', 'writer')
        covered.do('write', 5)
        fixture = runpy.run_path(str(CLIENT))['contents']
        gate = WorkerGate(self, 'WriteInput', 'i', fixture('a', 'younger', 'new')[:32].hex())
        old = self.status('a')
        first.begin('write')
        gate.arrived()
        self.wait_port('a', 'write_input', old, first)
        covered.do('sync', 8)
        self.advanced(old, self.status('a'), 'barrier')
        self.wait_port('a', 'write_input', old, first)
        self.snapshot('same-session file sync completed across unaccepted input')
        gate.still_held()
        if self.width == 1:
            # This cut cannot race a background sync of A: A's input
            # has yet to complete, much less become an accepted edit.
            self.kill_owner('a')
            gate.release()
            return {'a': ('control',), 'b': (), 'c': ()}
        gate.release()
        first.complete(6)
        self.advanced(old, self.status('a'), 'write_input')
        first.do('sync', 8)
        return {'a': ('control', 'younger'), 'b': (), 'c': ()}

    def require_tio5(self):
        # The client and provider must match before the first slot, not
        # after an old peer has already attempted the replacement write.
        contract = b'TIO5' + bytes([0xf1, 40, 48, 8, 16, 178, 6, 1, 10, 6, 2, 66])
        for index, mask, lane in ((3, ord('4'), 'small assembly only'), (4, 0xe1, 'unfunded returns'), (4, 0xc1, 'first-copy-only Rebalance'), (4, 0x81, 'file-only handoff'), (9, 50, 'pre-WideRead READ'), (12, 8, 'barrier without dependency loans'), (13, 2, 'Scrub'), (15, 6, 'Rebalance'), (13, 134, 'WideRead on Scrub')):
            obsolete = bytearray(contract)
            obsolete[index] = mask
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
                conn.settimeout(3)
                conn.connect(str(ADDRESS))
                conn.sendall(obsolete)
                require(not conn.recv(1), f'provider granted a slot for a different {lane} contract')
        # Register one disposable endpoint per lane, with no member rights
        # or work. Verify the listening peer, and close every returned fd.
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
            conn.settimeout(3)
            conn.connect(str(ADDRESS))
            peer, _, _ = struct.unpack('=iII', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            require(peer == self.provider.pid, 'wrong TIO5 registration peer')
            conn.sendall(contract)
            for lane in range(7):
                reply, ancillary, flags, _ = conn.recvmsg(1, socket.CMSG_SPACE(16))
                rights = [fd for level, kind, value in ancillary
                          if (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS)
                          for fd in array.array('i', value)]
                for fd in rights:
                    os.close(fd)
                require(reply == bytes([lane]) and len(rights) == (3 if lane == 6 else 1) and not flags & socket.MSG_CTRUNC,
                        'TIO5 provider did not grant the expected lanes')
        self.record('TIO5', provider=self.provider.pid)

    def exercise_sibling_fsync(self):
        # B always reaches the physical prefix first. A may have been
        # admitted before B and still own the disjoint WRITE ticket.
        self.require_tio5()
        member = self.members['a']
        root = Handle(self, 'a', 'older', 'dup-writer')
        child = (Handle(self, 'a', 'younger', 'dup-writer') if self.same_install
                 else Handle(self, 'c', 'older', 'dup-writer'))
        observers = [Handle(self, k, 'cold', 'reader') for k in ('a', 'c')]
        if self.same_install:
            require(root.ino != child.ino and min(root.ino, child.ino) > 1, 'expected distinct root inodes')
            observer_a = Handle(self, 'a', 'younger', 'reader')
            start = self.fuse_trace.stat().st_size
        else:
            require(root.ino == child.ino > 1, 'seed did not reuse the same local inode number')
        before_choice, mate, witness = selectors(member)
        require(before_choice == mate == witness and u64(before_choice, 8) and not any(before_choice[48:184]),
                'seed did not leave a settled choice without intent')
        generation, _, _, before_rows, before_queues = root_refs(member, before_choice)
        child_id, = before_rows.keys() - {ROOT_DATASET}
        self.record('sibling-seed', inode=root.ino, child_id=child_id.hex(), generation=generation,
                    choice=before_choice.hex(), rows={k.hex(): v.hex() for k, v in before_rows.items()},
                    queues={k.hex(): v.hex() for k, v in before_queues.items()})

        accepted = self.status('a')
        ordered = self.case == 'same-fsync-ordered'
        reverse = ordered or self.case == 'same-fsync-reverse'
        for handle in ((child, root) if reverse else (root, child)):
            handle.do('patch' if ordered and handle is child else 'write', 5)
        posted = self.status('a')
        require(not posted['selecting'] and not posted['installing'] and
                self.terminal(posted, 'write_input') == self.terminal(accepted, 'write_input') + 2 and
                self.terminal(posted, 'barrier') == self.terminal(accepted, 'barrier') and
                self.terminal(posted, 'write') == self.terminal(accepted, 'write') and
                selectors(member) == (before_choice,) * 3, 'fixture writes were not buffered without publication')
        prefix = WorkerGate(self, 'Barrier', 'w', member)
        root.begin('seal')
        b_offset, b_length = prefix.arrived()
        require(b_offset >= 294912 and 4096 < b_length <= 1 << 20 and
                read_at(member, b_offset, 96) == bytes(96), 'not a member append at the root close prefix stop')
        self.wait_port('a', 'barrier', posted, root)
        prefix_state = self.status('a')
        require(prefix_state['installing'] and not prefix_state['selecting'],
                'root prefix must hold an install turn, not a canonical checkpoint turn')
        require(selectors(member) == (before_choice,) * 3, 'prefix changed canonical choice')

        install = WorkerGate(self, 'Write', 'w', member)
        child.begin('seal')
        a_offset, a_length = install.arrived()
        require(a_offset >= 294912 and 4096 < a_length <= 1 << 20 and
                (a_offset + a_length <= b_offset or b_offset + b_length <= a_offset),
                'second file install is not a disjoint reserved range')
        unchanged_a = read_at(member, a_offset, a_length)
        self.wait_port('a', 'write', posted, child)
        prefix.still_held()
        root.blocked()
        prefix.release()
        root.complete(8)
        after_seal = self.status('a')
        require(not after_seal['selecting'] and after_seal['installing'] and
                after_seal['lanes']['barrier']['held'] == 0 and
                self.terminal(after_seal, 'barrier') == self.terminal(posted, 'barrier') + 1 and
                selectors(member) == (before_choice,) * 3 and
                read_at(member, b_offset, len(RAW_FRAME)) == RAW_FRAME and
                read_at(member, b_offset + b_length - 96, 96) == bytes(96),
                'root close did not finish one prefix without selecting a new root')

        def prior_still_held():
            install.still_held()
            self.wait_port('a', 'write', posted, child)
            require(read_at(member, a_offset, a_length) == unchanged_a, 'second file install spent its range early')

        prior_still_held()
        protected = None if ordered else WorkerGate(self, 'Barrier', 'p', member)
        root.begin('sync')
        if self.same_install:
            chan = self.fuse_ack(start, 25, pid=root.proc.pid)  # FLUSH of B's duplicate
            until(lambda: any(d == b'Q' and c == chan and op == 20 and pid == root.proc.pid
                              for d, c, _, op, pid, _, _, _ in self.fuse_events(start)),
                  3, 'no same-session FSYNC across disjoint FLUSH')
            prior_still_held()
            self.record('same-install-sync-received', channel=chan)
        if ordered:
            # The earlier partial buffer cannot prove independent coverage.
            # A cold read must still get through behind the waiting FSYNC.
            observers[0].do('base', 4)
            self.fuse_ack(start, 15, pid=observers[0].proc.pid, fd=chan)
            prior_still_held()
            root.blocked()
            stalled = self.status('a')
            require(not stalled['selecting'] and stalled['lanes']['barrier']['held'] == 0 and
                    self.terminal(stalled, 'barrier') == self.terminal(after_seal, 'barrier') and
                    selectors(member) == (before_choice,) * 3, 'sync skipped an incomplete buffer')
            install.release()
            child.complete(10)
            root.complete(10)
            self.fuse_ack(start, 20, pid=root.proc.pid, fd=chan)
            child.do('sync', 8)
            self.kill_owner('a')
            current, left, right = selectors(member)
            require(current == left == right and current != before_choice, 'ordered sync did not select')
            self.sibling_cold_choice = current
            return {'a': ('older', 'younger:patched'), 'c': ()}
        protected.arrived()
        self.wait_port('a', 'barrier', after_seal, root, selecting=True)
        prior_still_held()
        left, right, prepared = selectors(member)
        require(left == right == before_choice and u64(prepared, 0) == u64(before_choice, 0) + 1 and
                u64(prepared, 8) > u64(before_choice, 8) and not any(prepared[48:184]),
                'prepare did not leave two predecessor normals and one exact successor witness')
        new_gen, parent, b_receipt_gen, b_rows, b_queues = root_refs(member, prepared)
        require(parent == u64(before_choice, 8) and new_gen == generation + 1 and
                b_rows.keys() == before_rows.keys() and b_rows[child_id] == before_rows[child_id] and
                b_queues.get(child_id) == before_queues.get(child_id) and
                u64(b_rows[ROOT_DATASET], 1) > u64(before_rows[ROOT_DATASET], 1),
                'prepared root did not advance only the root dataset')
        # Both mount sessions must still serve exact bytes from their own
        # selected dataset while the shared provider holds both requests.
        for observer in observers:
            old_read = self.status('a')
            observer.do('base', 4)
            self.read_route(old_read, self.status('a'), False)
            protected.still_held()
            root.blocked()
            install.still_held()
        protected.continue_to_full_sync()
        root.blocked()
        prior_still_held()
        selecting = self.status('a')
        require(selecting['selecting'] and selecting['installing'] and selecting['lanes']['barrier']['held'] == 1 and
                self.terminal(selecting, 'barrier') == self.terminal(after_seal, 'barrier') + 1 and
                selectors(member) == (prepared,) * 3, 'full sync did not cover the same selected witness')
        if self.case == 'same-fsync-loss':
            # Process-visible selector bytes, not a successful durability
            # receipt. Neither FSYNC nor FLUSH has its terminal status.
            self.kill_service()
            for gate in (protected, install):
                gate.proc.wait(timeout=4)
            for h in (root, child):
                h.complete(6, errors=(errno.EIO,))
            self.status('a', lost=True)
            observer_a.begin('sync').complete(6, errors=(errno.EIO,))
            self.status('a', lost=True)
            self.kill_owner('a')
            require(selectors(member) == (prepared,) * 3 and read_at(member, a_offset, a_length) == unchanged_a,
                    'provider loss changed the observed selector or spent the held range')
            self.sibling_cold_choice = prepared
            return {'a': ('older',), 'c': ()}
        protected.release()
        root.complete(8)
        after_root = self.status('a')
        require(not after_root['selecting'] and after_root['installing'] and
                self.terminal(after_root, 'barrier') == self.terminal(after_seal, 'barrier') + 2 and
                selectors(member) == (prepared,) * 3, 'root FSYNC did not complete the exact provider selection')
        prior_still_held()
        self.record('sibling-b-durable', choice=prepared.hex(), root_row=b_rows[ROOT_DATASET].hex(),
                    child_row=b_rows[child_id].hex(), prior_offset=a_offset, prior_length=a_length,
                    prior_sha256=hashlib.sha256(unchanged_a).hexdigest())

        if self.same_install:
            self.fuse_ack(start, 20, pid=root.proc.pid, fd=chan)
            observer_a.do('refault-new', 4)
            self.fuse_ack(start, 15, pid=observer_a.proc.pid, fd=chan)
            prior_still_held()
        if self.case in ('same-fsync-cut', 'sibling-fsync-cut'):
            self.kill_owner('a', blocked=child)
            install.still_held()
            # Keep WRITE stopped until the provider is gone. It cannot run
            # an orphaned request after the owner dies and rescue the cut.
            self.kill_service()
            install.proc.wait(timeout=4)
            require(selectors(member) == (prepared,) * 3 and read_at(member, a_offset, a_length) == unchanged_a,
                    'early cut changed the selected choice or spent the held range')
            self.sibling_cold_choice = prepared
            return {'a': ('older',), 'c': ()}

        install.release()
        child.complete(10)
        acknowledged = selectors(member) if not self.same_install else None
        rejoined = self.status('a')
        installed = read_at(member, a_offset, a_length)
        a_receipt_gens = install_receipt_generations(installed)
        require(not rejoined['installing'] and self.terminal(rejoined, 'write') == self.terminal(posted, 'write') + 1 and
                installed != unchanged_a and max(a_receipt_gens) < b_receipt_gen,
                'second file did not rejoin its original WRITE with older placement generations')
        if self.same_install:
            # The root does not auto-commit on this close. The following
            # sync must cover A's own install without repeating its WRITE.
            child.do('sync', 8)
            self.fuse_ack(start, 20, pid=child.proc.pid, fd=chan)
            self.kill_owner('a')
            current, left, right = selectors(member)
            require(current == left == right and read_at(member, a_offset, a_length) == installed,
                    'incomplete same-root selection or changed install')
            gen, _, _, rows, queues = root_refs(member, current)
            require(gen > new_gen and rows.keys() == b_rows.keys() and
                    rows[ROOT_DATASET] != b_rows[ROOT_DATASET] and rows[child_id] == b_rows[child_id] and
                    queues.get(child_id) == b_queues.get(child_id), 'expected another root-only advance')
            self.sibling_cold_choice = current
            return {'a': ('older', 'younger'), 'c': ()}
        # Named attachments keep auto-commit. A future resumable commit
        # must still select before close replies, not let a later FSYNC
        # rescue an early acknowledgement. The old/new byte oracle alone
        # cannot distinguish those two cases.
        final, left, right = acknowledged
        steps = u64(final, 0) - u64(prepared, 0)
        require(final == left == right and steps in (1, 2) and not rejoined['selecting'],
                'attachment acknowledged close without its own settled successor')
        selected = root_refs(member, final)
        # A queue-only publication can race the first sample after CLOSE,
        # not just the subsequent clean FSYNC. Walk one exact parent at
        # most, never hunt for a suitable dataset version in raw history.
        if steps == 2:
            parent = selected[1]
            require(u64(prepared, 8) < parent < u64(final, 8), 'invalid close receipt order')
            close = root_at_receipt(member, parent)
            require_reclaim(parent, close, selected)
            require(selected[4].get(ROOT_DATASET) == b_queues.get(ROOT_DATASET),
                    'attachment reclaim changed root queue')
        else:
            close = selected
        final_gen, final_parent, _, final_rows, final_queues = close
        require(final_gen == new_gen + 1 and final_parent == u64(prepared, 8) and
                final_rows.keys() == b_rows.keys() and final_rows[ROOT_DATASET] == b_rows[ROOT_DATASET] and
                final_queues.get(ROOT_DATASET) == b_queues.get(ROOT_DATASET) and final_rows[child_id] != b_rows[child_id],
                'attachment selection did not preserve the acknowledged root dataset')
        self.record('sibling-a-close-durable', choice=final.hex(), close_generation=final_gen,
                    child_row=final_rows[child_id].hex(),
                    install_receipt_gens=a_receipt_gens, root_receipt_gen=b_receipt_gen)
        child.do('sync', 8)
        self.record('sibling-following-sync', expected=final.hex(), observed=selectors(member)[0].hex(),
                    before=rejoined, after=self.status('a'), install_intact=read_at(member, a_offset, a_length) == installed)
        self.kill_owner('a')
        current, left, right = selectors(member)
        require(current == left == right and read_at(member, a_offset, a_length) == installed,
                'post-close fsync left an incomplete selection or rebuilt the original install')
        require(steps == 1 or current == final, 'multiple reclaim selections after attachment close')
        same_or_reclaim(member, final, current)
        self.sibling_cold_choice = current
        return {'a': ('older',), 'c': ('older',)}

    def mounted_times(self, reader):
        start = self.fuse_trace.stat().st_size
        got = reader.do('stat-times', 4)
        self.fuse_ack(start, 3, pid=reader.proc.pid)  # real FUSE_GETATTR
        return {key: got[key] for key in ('atime', 'mtime', 'ctime')}

    def exercise_hosted_atime(self):
        member = self.members['a']
        root = Handle(self, 'a', 'older', 'dup-writer')
        reader = Handle(self, 'a', 'cold', 'reader')
        noatime = Handle(self, 'a', 'control', 'noatime-reader')
        # A buffered cache miss can be an asynchronous readahead even
        # for one page. Force only the cancellation probe to stay attached
        # to its submitting task through the kernel's interruptible wait.
        negative = Handle(self, 'a', 'younger', 'interruptible')
        if self.atime_policy == 'relatime':
            # Relatime may advance at readable open. Establish the old
            # timestamp on the already open descriptions before the cut.
            for handle in (reader, noatime, negative):
                handle.do('age', 5)
        initial = [self.mounted_times(handle) for handle in (reader, noatime, negative)]
        require(all(row['atime'] < row['mtime'] for row in initial), 'unqualified old atime fixture')
        before = selectors(member)
        require(before == (before[0],) * 3 and u64(before[0], 8), 'unsettled atime seed')
        root.do('write', 5)
        root.do('seal', 8)
        closed = self.status('a')
        require(selectors(member) == before and not closed['installing'] and not closed['selecting'],
                'atime fixture did not settle one ordinary close prefix')

        protected = WorkerGate(self, 'Barrier', 'p', member)
        root.begin('sync')
        protected.arrived()
        self.wait_port('a', 'barrier', closed, root, selecting=True)
        left, right, prepared = selectors(member)
        require((left, right) == before[:2] and u64(prepared, 0) == u64(left, 0) + 1,
                'atime control must hold a real prepared successor')
        held_choice = (left, right, prepared)
        held = self.status('a')

        def held_after():
            protected.still_held()
            root.blocked()
            now = self.status('a')
            require(now['selecting'] and now['lanes']['barrier']['held'] == 1 and
                    selectors(member) == held_choice and
                    all(now['lanes'][name] == held['lanes'][name]
                        for name in ('barrier', 'write', 'write_input')),
                    'read or stat changed publication while checkpoint was held')
            return now

        def read_times(handle, command, *, cold=False, suppress=False):
            old = held_after()
            start = self.fuse_trace.stat().st_size
            handle.do(command, 4)
            chan = self.fuse_ack(start, 15, pid=handle.proc.pid)
            if suppress:
                require(any(row[0] == b'O' and row[1] == chan and row[3] == 15 and
                            row[4] == handle.proc.pid and row[5] == handle.ino and row[7] & os.O_NOATIME
                            for row in self.fuse_events(start)), 'no O_NOATIME on the actual FUSE READ')
            now = self.mounted_times(handle)
            after = held_after()
            if cold:
                self.read_route(old, after, False)
            else:
                self.advanced(old, after, 'read')
            return now

        first = read_times(reader, 'base', cold=True)
        # A second successful hosted READ distinguishes strictatime from
        # relatime after the first update made atime newer than mtime/ctime.
        second = read_times(reader, 'refault-base')
        require(all(row[key] == initial[0][key] for row in (first, second) for key in ('mtime', 'ctime')),
                'read atime must not change mtime or ctime')
        if self.atime_policy == 'noatime':
            require(first == second == initial[0], 'noatime mount recorded a read timestamp')
        else:
            require(first['atime'] > max(initial[0].values()), 'old atime did not advance under selection')
            if self.atime_policy == 'strictatime':
                require(second['atime'] > first['atime'], 'strictatime did not advance on the second READ')
            else:
                require(second == first, 'relatime advanced twice without a newer modification')
        require(read_times(noatime, 'base', cold=True, suppress=True) == initial[1],
                'O_NOATIME READ changed timestamps')

        start = self.fuse_trace.stat().st_size
        negative.do('eof', 4)
        require(self.mounted_times(negative) == initial[2], 'EOF changed timestamps')
        self.record('atime-eof', fuse_read=any(row[0] == b'Q' and row[3] == 15 and row[4] == negative.proc.pid
                                              for row in self.fuse_events(start)))
        old = held_after()
        pending_read = WorkerGate(self, 'Read', 'r', member)
        start = self.fuse_trace.stat().st_size
        negative.begin('interrupt-read')
        pending_read.arrived()
        self.wait_port('a', 'read', old, negative)
        requests = [row for row in self.fuse_events(start) if row[0] == b'Q' and row[3] == 15 and
                    row[4] == negative.proc.pid and row[5] == negative.ino]
        require(len(requests) == 1, 'interrupted read did not issue one real hosted FUSE READ')
        _, chan, read_id, *_ = requests[0]
        negative.proc.send_signal(signal.SIGUSR1)
        until(lambda: any(row[0] == b'Q' and row[1] == chan and row[3] == 36 and row[6] == read_id
                          for row in self.fuse_events(start)), 4, 'no FUSE_INTERRUPT for the exact parked READ')
        pending_read.release()
        require(negative.complete(6)['interrupted'], 'client did not report interruption')
        until(lambda: self.terminal(self.status('a'), 'read', 'member_terminal') >
              self.terminal(old, 'read', 'member_terminal'), 5, 'cancelled READ lost terminal custody')
        require(self.mounted_times(negative) == initial[2], 'interrupted hosted READ changed timestamps')
        held_after()
        self.record('hosted-atime', policy=self.atime_policy, initial=initial, first=first, second=second)

        protected.continue_to_full_sync()
        root.blocked()
        require(selectors(member) == (prepared,) * 3, 'wrong full-sync selector after atime reads')
        protected.release()
        root.complete(8)
        done = self.status('a')
        require(not done['selecting'] and selectors(member) == (prepared,) * 3 and
                self.terminal(done, 'barrier') == self.terminal(closed, 'barrier') + 2,
                'atime caused an extra checkpoint or changed the original selection')
        require(self.mounted_times(reader) == second, 'joining the original selection lost visible atime')
        self.sibling_cold_choice = prepared
        self.kill_owner('a')
        return {'a': ('older',), 'c': ()}

    def exercise_writeback_native(self):
        self.require_tio5()
        member = self.members['a']
        partial = Handle(self, 'a', 'older', 'write-only')
        mapped = Handle(self, 'a', 'younger', 'mapped-sync')
        reader = Handle(self, 'a', 'cold', 'reader')
        initial_atime = None
        if self.atime_wb:
            old_times = self.mounted_times(partial)
            initial_atime = old_times['atime']
            require(initial_atime < old_times['mtime'], 'unqualified writeback atime fixture')
        start = self.fuse_trace.stat().st_size
        partial.do('deny-read')
        require(not any(row[0] == b'Q' and row[3] == 15 and row[5] == partial.ino
                        for row in self.fuse_events(start)), 'userspace O_WRONLY read reached FUSE')

        read_base = self.status('a')
        gate = WorkerGate(self, 'Read', 'r', member)
        start = self.fuse_trace.stat().st_size
        partial.begin('patch')
        gate.arrived()
        self.wait_port('a', 'read', read_base, partial)
        fills = [row for row in self.fuse_events(start)
                 if row[0] == b'Q' and row[3] == 15 and row[4] == partial.proc.pid and row[5] == partial.ino]
        require(len(fills) == 1, 'unqualified PageFill: no real write-only read-before-write request')
        _, chan, fill_id, *_ = fills[0]
        require(not any(row[:3] == (b'A', chan, fill_id) for row in self.fuse_events(start)),
                'write-only page fill was acknowledged before its held member read')
        gate.release()
        partial.complete(8)
        self.fuse_ack(start, 15, pid=partial.proc.pid, fd=chan)
        self.read_route(read_base, self.status('a'), False)
        if self.atime_wb:
            require(self.mounted_times(partial)['atime'] == initial_atime,
                    'kernel-only writeback page fill advanced atime')
        partial.do('sync', 8)
        partial.do('close', 8)

        settled = selectors(member)
        require(settled == (settled[0],) * 3 and u64(settled[0], 8), 'partial edit did not settle')
        old = self.status('a')
        final_sync = WorkerGate(self, 'Barrier', 'p', member)
        start = self.fuse_trace.stat().st_size
        mapped.begin('mapped-sync')
        final_sync.arrived()
        prefix = selectors(member)
        require(prefix == (prefix[0],) * 3 and self.status('a')['installing'],
                'mapped WRITE did not start with the protected file prefix')
        same_or_reclaim(member, settled[0], prefix[0])
        final_sync.continue_to_prepare()
        previous, normal, prepared = selectors(member)
        require(previous == normal and u64(prepared, 0) == u64(previous, 0) + 1,
                'mapped WRITE did not stop at its real prepared successor')
        require(previous == prefix[0], 'intervening selector after mapped file prefix')
        mapped.blocked()
        final_sync.continue_to_full_sync()
        held = self.status('a')
        mapped.blocked()
        left, right, witness = selectors(member)
        require(left == right == witness == prepared and
                held['selecting'] and held['lanes']['barrier']['held'] == 1 and
                self.terminal(held, 'write_input') == self.terminal(old, 'write_input') + 1,
                'unqualified mapped WRITE: no selected host checkpoint with original input')
        trace = list(self.fuse_events(start))
        fills = [row for row in trace if row[0] == b'Q' and row[1] == chan and row[3] == 15 and
                 row[4] == mapped.proc.pid and row[5] == mapped.ino]
        writes = [row for row in trace if row[0] == b'Q' and row[1] == chan and row[3] == 16 and
                  row[5] == mapped.ino and row[7] & 1]  # actual FUSE_WRITE_CACHE
        require(len(fills) == len(writes) == 1 and fills[0][6] == writes[0][6],
                'unqualified mapped WRITE: no FUSE_WRITE_CACHE on the sole real O_SYNC handle')
        write_id = writes[0][2]
        require(not any(row[:3] == (b'A', chan, write_id) for row in trace),
                'mapped WRITE acknowledged before its protected sync (possibly a later FSYNC instead)')
        self.record('wb-native-held', read_fill=fills[0], mapped_write=writes[0], choice=witness.hex())
        reader.do('base', 4)
        self.read_route(held, self.status('a'), False)
        final_sync.still_held()
        mapped.blocked()
        require(selectors(member) == (witness,) * 3 and
                not any(row[:3] == (b'A', chan, write_id) for row in self.fuse_events(start)),
                'selected choice or pending WRITE changed before the gate was released')
        # Save exactly what was selected for the original WRITE, before
        # the kernel can supply a subsequent timestamp SETATTR and FSYNC.
        # Neither the copy nor the later sync proves this barrier succeeded.
        self.mapped_cut = self.work / 'mapped-cut.img'
        self.mapped_choice = witness
        self.run('save-mapped-cut', ['cp', '--sparse=always', '--reflink=never', '--', member, self.mapped_cut])
        final_sync.still_held()
        mapped.blocked()
        require(selectors(member) == selectors(self.mapped_cut) == (witness,) * 3,
                'mapped choice changed before the protected response')
        final_sync.release()
        mapped.complete(8)
        self.fuse_ack(start, 16, fd=chan)
        done = self.status('a')
        self.record('wb-following-sync', expected=witness.hex(), observed=selectors(member)[0].hex(),
                    before=held, after=done)
        require(not done['selecting'] and done['lanes']['barrier']['held'] == 0,
                'worker still selecting after the mapped sync')
        self.kill_owner('a')
        current, left, right = selectors(member)
        require(current == left == right, 'unstable cut after mapped sync')
        # The WRITE owes exactly the outstanding final barrier. A later
        # SETATTR on this handle may itself force a full publication. Only
        # count its two barriers after proving both RPCs and the one-step
        # successor; do not infer a timestamp edit from the terminal count.
        expected = 1
        events = list(self.fuse_events(start))
        ack = next(i for i, row in enumerate(events) if row[:3] == (b'A', chan, write_id))
        times = [(i, row) for i, row in enumerate(events) if row[0] == b'Q' and row[1] == chan
                 and row[3] == 4 and row[5] == mapped.ino]
        if times and current != witness:
            require(len(times) == 1, 'ambiguous timestamp successor')
            at, edit = times[0]
            require(at > ack and edit[6] == writes[0][6] and edit[7] == 0x460,
                    'timestamp operation did not follow mapped WRITE on the original handle')
            self.fuse_ack(start, 4, fd=chan)
            self.fuse_ack(start, 20, fd=chan)
            time_ack = next(i for i, row in enumerate(events) if row[:3] == (b'A', chan, edit[2]))
            require(time_ack > at and any(row[0] == b'Q' and row[1] == chan and row[3] == 20
                    and row[5] == mapped.ino for row in events[time_ack + 1:]),
                    'FSYNC did not follow timestamp SETATTR')
            gen, _, _, rows, _ = root_refs(member, witness)
            new_gen, parent, _, new_rows, _ = root_refs(member, current)
            child = next(k for k in rows if k != ROOT_DATASET)
            require(new_gen == gen + 1 and parent == u64(witness, 8) and
                    u64(current, 0) == u64(witness, 0) + 1 and rows[child] == new_rows[child],
                    'later kernel timestamp sync did not preserve the mapped choice as its parent')
            expected += 2
        elif current != witness:
            same_or_reclaim(member, witness, current)
        require(self.terminal(done, 'barrier') == self.terminal(held, 'barrier') + expected,
                'wrong number of barriers for mapped WRITE and its verified successor')
        self.sibling_cold_choice = current
        return {'a': ('older:patched', 'younger'), 'c': ()}

    def exercise_ro_sibling(self):
        self.require_tio5()
        self.permit_ro_syncfs_delivery()
        member = self.members['a']
        root = Handle(self, 'a', 'older', 'dup-writer')
        # Open before the holds to isolate sync and cleanup from OPEN and
        # LOOKUP. Use a distinct cold payload at each physical stop.
        readers = [Handle(self, 'c', name, 'dup-reader') for name in ('cold', 'control', 'younger')]
        before = selectors(member)
        require(before == (before[0],) * 3 and u64(before[0], 8), 'unsettled root seed')
        write_base = self.status('a')
        root.do('write', 5)
        seal_base = self.status('a')
        require(selectors(member) == before and not seal_base['installing'] and not seal_base['selecting'] and
                self.terminal(seal_base, 'write_input') == self.terminal(write_base, 'write_input') + 1 and
                all(seal_base['lanes'][name] == write_base['lanes'][name] for name in ('barrier', 'write')),
                'root edit did not stay buffered before close')

        def while_held(reader, gate, choice, *, selecting):
            held = self.status('a')
            require(held['lanes']['barrier']['held'] == 1 and held['selecting'] is selecting and
                    held['installing'] is not selecting, 'wrong root publication phase')

            def unchanged(now):
                gate.still_held()
                root.blocked()
                require(selectors(member) == choice and now['selecting'] == held['selecting'] and
                        now['installing'] == held['installing'] and
                        all(now['lanes'][name] == held['lanes'][name]
                            for name in ('barrier', 'write', 'write_input')),
                        'RO operation altered the root choices or mutation lanes')

            start = self.fuse_trace.stat().st_size
            reader.do('base', 4)
            chan = self.fuse_ack(start, 15, pid=reader.proc.pid)  # FUSE_READ
            now = self.status('a')
            self.read_route(held, now, False)
            unchanged(now)
            self.record('ro-sibling-held', channel=chan, root_choice=[row.hex() for row in choice],
                        selecting=selecting)

            for cmd, opcodes in (('sync-mount', (50,)), ('sync-dir', (30,)), ('sync', (20,)),
                                 ('seal', (25,)), ('close-dir', (29,)), ('close', (25, 18))):
                start = self.fuse_trace.stat().st_size
                reader.do(cmd, 3)
                for opcode in opcodes:
                    # The release callbacks may arrive after close() returned
                    # and need not carry the closing task's PID. The earlier
                    # READ pinned the child channel, separate from the root.
                    self.fuse_ack(start, opcode, fd=chan)
                unchanged(self.status('a'))

        prefix = WorkerGate(self, 'Barrier', 'w', member)
        root.begin('seal')
        offset, length = prefix.arrived()
        require(offset >= 294912 and 4096 < length <= 1 << 20, 'wrong root close append')
        self.wait_port('a', 'barrier', seal_base, root)
        while_held(readers[0], prefix, before, selecting=False)
        prefix.release()
        root.complete(8)
        closed = self.status('a')
        require(selectors(member) == before and not closed['installing'] and
                self.terminal(closed, 'barrier') == self.terminal(seal_base, 'barrier') + 1,
                'root close did not finish one ordinary prefix')

        protected = WorkerGate(self, 'Barrier', 'p', member)
        root.begin('sync')
        protected.arrived()
        self.wait_port('a', 'barrier', closed, root, selecting=True)
        left, right, prepared = selectors(member)
        require((left, right) == before[:2] and u64(prepared, 0) == u64(left, 0) + 1,
                'root prepare did not stage one successor without moving either normal choice')
        while_held(readers[1], protected, (left, right, prepared), selecting=True)
        protected.continue_to_full_sync()
        full = self.status('a')
        require(self.terminal(full, 'barrier') == self.terminal(closed, 'barrier') + 1,
                'root full sync is not the second barrier operation')
        while_held(readers[2], protected, (prepared,) * 3, selecting=True)
        protected.release()
        root.complete(8)
        done = self.status('a')
        require(not done['installing'] and not done['selecting'] and selectors(member) == (prepared,) * 3 and
                self.terminal(done, 'barrier') == self.terminal(closed, 'barrier') + 2,
                'root did not finish its original protected fsync')
        self.sibling_cold_choice = prepared
        self.kill_owner('a')
        return {'a': ('older',), 'c': ()}

    def exercise_read_vs_write(self):
        # Reverse-direction width-one control. Stage B's prefix before the
        # READ hold so B's later close has a reason to take physical WRITE.
        reader = Handle(self, 'c', 'cold', 'reader')
        older = Handle(self, 'b', 'older', 'writer')
        younger = Handle(self, 'b', 'younger', 'writer')
        for handle in (older, younger):
            handle.do('write', 5)
        prefix = WorkerGate(self, 'Barrier', 'w', self.members['b'])
        before_prefix = self.status('b')
        older.begin('close')
        prefix.arrived()
        self.wait_port('b', 'barrier', before_prefix, older, installing=True)
        gate = WorkerGate(self, 'Read', 'r', self.members['a'])
        before_read = self.status('a')
        reader.begin('base')
        gate.arrived()
        self.wait_port('a', 'read', before_read, reader)
        before_write = self.status('b')
        before_syscalls = self.io('Write', 'syscw')
        younger.begin('close')
        until(lambda: self.terminal(self.status('b'), 'write') > self.terminal(before_write, 'write'),
              6, 'physical WRITE did not finish with READ held')
        require(self.io('Write', 'syscw') > before_syscalls, 'no physical WRITE worker syscall')
        require(self.terminal(self.status('b'), 'write', 'predecessor_terminal') >
                self.terminal(before_write, 'write', 'predecessor_terminal'), 'missing write predecessor')
        gate.still_held()
        prefix.still_held()
        self.wait_port('a', 'read', before_read, reader)
        self.snapshot('READ held across independent physical WRITE')
        gate.release()
        reader.complete(6)
        self.read_route(before_read, self.status('a'), False)
        prefix.release()
        older.complete(12)
        younger.complete(12)
        reader.do('close')
        for name in ('older', 'younger'):
            verifier = Handle(self, 'b', name, 'reader')
            verifier.do('new')
            verifier.do('sync', 8)
            verifier.do('close')
        return {'a': (), 'b': ('older', 'younger'), 'c': ()}

    def exercise_write_lane(self):
        # A staged but unreturned prefix disables the fast protected append
        # for the next file *in that Pool*, not in the other owner. Hold one
        # exact prefix per Pool (B posted behind A at width one) to exercise
        # detached placement rather than prove BARRIER twice.
        a0, b0 = (Handle(self, k, 'older', 'writer') for k in 'ab')
        a1 = Handle(self, 'c', 'younger', 'writer')
        b1 = Handle(self, 'b', 'younger', 'writer')
        cold = Handle(self, 'c', 'cold', 'reader')
        for handle in (a0, b0, a1, b1):
            handle.do('write', 5)
        prefix = WorkerGate(self, 'Barrier', 'w', self.members['a'], self.members['b'])
        old_a, old_b = self.status('a'), self.status('b')
        a0.begin('close')
        prefix.arrived()
        self.wait_port('a', 'barrier', old_a, a0, installing=True)
        b0.begin('close')
        if self.width == 2:
            prefix.arrived(1)
        self.wait_port('b', 'barrier', old_b, b0, installing=True)
        install = WorkerGate(self, 'Write', 'w', self.members['a'])
        pre_a, pre_b = self.status('a'), self.status('b')
        a1.begin('close')
        install.arrived()
        self.wait_port('a', 'write', pre_a, a1)
        before_syscalls = self.io('Write', 'syscw')
        b1.begin('close')
        if self.width == 1:
            self.wait_port('b', 'write', pre_b, b1)
        else:
            until(lambda: self.terminal(self.status('b'), 'write') > self.terminal(pre_b, 'write'),
                  6, 'B did not finish its physical member install')
            require(self.io('Write', 'syscw') > before_syscalls, 'no independent WRITE worker syscall')
            # B's install returned, but retaining the old prefix can still
            # prevent the file from acknowledging canonical publication.
            b1.blocked()
        old_read = self.status('a')
        cold.do('base', 6)
        self.read_route(old_read, self.status('a'), False)
        install.still_held()
        prefix.still_held()
        self.wait_port('a', 'write', pre_a, a1)
        self.snapshot('WRITE held with detached peer demand and independent member READ')
        install.release()
        until(lambda: self.terminal(self.status('a'), 'write') > self.terminal(pre_a, 'write')
              and self.terminal(self.status('b'), 'write') > self.terminal(pre_b, 'write'),
              8, 'physical installs did not both return before prefix release')
        prefix.release()
        for handle in (a0, b0, a1, b1):
            handle.complete(12)
        cold.do('close')
        # Validate file durability separately from the physical-lane return.
        for k, name in (('a', 'older'), ('b', 'older'), ('b', 'younger'), ('c', 'younger')):
            handle = Handle(self, k, name, 'reader')
            handle.do('new')
            handle.do('sync', 8)
            handle.do('close')
        return {'a': ('older',), 'b': ('older', 'younger'), 'c': ('younger',)}

    def roster(self):
        if self.case == 'explicit-slots':
            require(not list((RUN / 'host-io').glob('worker-*')),
                    'valid explicit policy unexpectedly created automatic worker slots')
            paths = [RUN / 'worker-slots' / f'slot-{i}' for i in range(3)]
        else:
            require(not (RUN / 'worker-slots').exists(), 'automatic case acquired explicit policy')
            paths = [RUN / 'host-io' / f'worker-{i}' for i in range(29, 32)]
            require(set((RUN / 'host-io').glob('worker-*')) == set(paths),
                    'four-CPU mounted owners did not select the expected nested suffix')
        for path in paths:
            meta = path.lstat()
            require(stat.S_ISREG(meta.st_mode) and meta.st_uid == 0 and meta.st_nlink == 1,
                    f'unsafe roster identity {path}')
            require(meta.st_mode & (0o022 if self.case == 'explicit-slots' else 0o077) == 0,
                    f'unsafe roster permissions {path}')
        self.record('roster', entries=[(path, path.stat().st_ino) for path in paths])
        return paths

    def probe_roster(self, paths, timeout):
        p = self.spawn('roster-holder', [sys.executable, '-I', '-B', CLIENT, 'slots', *paths], pipe=True)
        require(select.select([p.stdout], [], [], max(0, timeout))[0], 'no kernel-lock observation')
        line = p.stdout.readline()
        require(line, 'slot holder failed before observing the roster')
        row = json.loads(line)
        self.record('roster-lock', pid=p.pid, observed=row)
        if row['event'] == 'locked':
            return p
        require(row['event'] == 'occupied' and p.wait(timeout=2) == 0,
                'unexpected roster acquisition result')
        return None

    def lock_roster(self, paths, *, wait=5):
        deadline = CLOCK() + wait
        while True:
            holder = self.probe_roster(paths, deadline - CLOCK())
            if holder is not None:
                return holder
            require(CLOCK() < deadline, 'workers did not release their roster debit')
            time.sleep(0.02)

    def release_roster(self, holder, *, kill=False):
        if kill:
            holder.kill()
        else:
            holder.stdin.write(b'R')
            holder.stdin.flush()
        require(holder.wait(timeout=3) == (-signal.SIGKILL if kill else 0), 'slot-holder release failed')
        self.record('roster-release', pid=holder.pid, killed=kill)

    def exercise_roster(self):
        paths = self.roster()
        if self.case == 'explicit-slots':
            for k in 'ab':
                require(self.status(k)['lanes']['read']['slots'] == 2,
                        'explicit import cap did not limit READ submission ports')
        # Two rounds avoid counting a one-off startup race as progress. Use
        # disjoint file keys on B; verify member terminals, not cache hits.
        for round_id, (first, second) in enumerate((('cold', 'control'), ('older', 'younger'))):
            holder = self.lock_roster(paths)
            a = Handle(self, 'c', first, 'reader')
            b = Handle(self, 'b', first, 'reader')
            late = Handle(self, 'b', second, 'reader')
            paired = self.width == 2 and round_id == 1
            targets = ('a', 'b') if paired else ('a',)
            gate = WorkerGate(self, 'Read', 'r', *(self.members[k] for k in targets))
            old_a, old_b = self.status('a'), self.status('b')
            a.begin('base')
            gate.arrived()  # A can enter even while the holder owns all slots.
            self.wait_port('a', 'read', old_a, a)
            b.begin('base')
            self.wait_port('b', 'read', old_b, b)
            gate.still_held()
            if paired:
                gate.no_arrival(0.1)
            require(holder.poll() is None, 'cross-process lock vanished while B was queued')
            # A normal close and process death must both restore availability.
            self.release_roster(holder, kill=round_id != 0)
            if paired:
                gate.arrived(target=1)
                self.wait_port('b', 'read', old_b, b)
                # While A and B are both inside real member syscalls,
                # only one of them can owe a roster slot. Separate opens
                # must find the other two still available.
                free = []
                for path in paths:
                    probe = self.probe_roster([path], 3)
                    if probe is not None:
                        free.append(probe)
                require(len(free) == 2, 'two stopped READ workers must consume exactly one node slot')
                gate.still_held()
                for probe in free:
                    self.release_roster(probe)
            elif self.width == 2:
                b.complete(6)
                self.read_route(old_b, self.status('b'), False)
                late.do('base', 6)
                gate.still_held()
                self.wait_port('a', 'read', old_a, a)
            else:
                self.wait_port('b', 'read', old_b, b)
            gate.release()
            a.complete(6)
            self.read_route(old_a, self.status('a'), False)
            if paired or self.width == 1:
                b.complete(6)
                late.do('base', 6)
            new_b = self.status('b')
            require(self.terminal(new_b, 'read', 'member_terminal') >=
                    self.terminal(old_b, 'read', 'member_terminal') + 2,
                    'peer burst did not collect both member reads')
            for k in 'ab':
                require(self.status(k)['lanes']['read']['held'] == 0, 'READ port retained after burst')
            for handle in (a, b, late):
                handle.do('close')
            self.release_roster(self.lock_roster(paths))
        return {k: () for k in 'abc'}

    def exercise_primitive_roster(self):
        paths = self.roster()
        # Occupy only the optional identities. The last identity remains
        # lockable throughout the refused scrub, as does base SCRUB service.
        holder = self.lock_roster(paths[:-1])

        def scrub(k):
            before = self.status(k, full=True)
            peer = self.spawn('scrub-' + k, self.ctl_cmd('scrub', k, '--json'), pipe=True)
            raw, _ = peer.communicate(timeout=25)
            self.record('scrub', pool=k, rc=peer.returncode, result=raw.decode(errors='replace'))
            require(peer.returncode == 0, 'mounted scrub refused')
            report = json.loads(raw)
            require(report['pass'] and report['state_source'] == 'live-owner'
                    and report['blocks_clean'] == report['blocks_scanned']
                    and report['blocks_clean'] > 8, 'scrub did not verify the chunked fixture')
            after = self.status(k, full=True)
            self.advanced(before['host_io'], after['host_io'], 'scrub')
            require(after['host_scrub_verified_records'] > before['host_scrub_verified_records'],
                    'scrub did not validate hosted records')
            return after['primitive_dispatches']['verify'] - before['primitive_dispatches']['verify']

        for k in 'ab':
            require(scrub(k) == 0, 'verify dispatched without optional host credit')
        self.release_roster(self.lock_roster(paths[-1:]))
        self.release_roster(holder)
        for k in 'ab':
            require(scrub(k) > 0, 'eligible mounted scrub did not dispatch shared verify gangs')
            self.release_roster(self.lock_roster(paths))

        # Two *base* requests, with no extra Pool or node debit. This
        # distinguishes yielding to foreground demand from running out of
        # slots. Neither request changes the scrub's view of the Pool.
        reader = Handle(self, 'a', 'cold', 'reader')
        writer = Handle(self, 'a', 'younger', 'writer')
        fixture = runpy.run_path(str(CLIENT))['contents']
        read = WorkerGate(self, 'Read', 'r', self.members['a'])
        upload = WorkerGate(self, 'WriteInput', 'i', fixture('a', 'younger', 'new')[:32].hex())
        old = self.status('a')
        reader.begin('base')
        read.arrived()
        writer.begin('write')
        upload.arrived()

        def pressure(reads, inputs):
            load = self.status('a')['primitive_pressure']
            require(load['posted'] == {'read': reads, 'write': 0, 'write_input': inputs}
                    and load['ordinary_debits'] == 0, f'wrong base pressure: {load}')
            return load['deferrals']

        self.release_roster(self.lock_roster(paths))
        before = pressure(1, 1)
        require(scrub('a') == 0 and pressure(1, 1) > before,
                'verification did not yield to two posted base requests')
        require(scrub('b') > 0, 'foreground pressure escaped the affected Pool')
        self.release_roster(self.lock_roster(paths))
        self.wait_port('a', 'read', old, reader)
        self.wait_port('a', 'write_input', old, writer)
        upload.still_held()
        read.release()
        reader.complete(6)
        self.read_route(old, self.status('a'), False)
        pressure(0, 1)
        require(scrub('a') > 0, 'verification did not resume with one base request')
        self.wait_port('a', 'write_input', old, writer)
        upload.release()
        writer.complete(6)
        self.advanced(old, self.status('a'), 'write_input')
        writer.do('sync', 8)
        writer.do('close')
        reader.do('close')
        pressure(0, 0)
        self.release_roster(self.lock_roster(paths))
        return {'a': ('--with-primitive', 'younger'), 'b': ('--with-primitive',), 'c': ()}

    def export_reclaim(self):
        # The last export releases every slot. The idle peer may then exit
        # cleanly before the next mount. Never accept a peer switch while
        # mounted or reuse an unchecked replacement between imports.
        require(self.provider.poll() is None, 'provider died before export')
        self.export('a')
        self.provider.kill()
        rc = self.provider.wait(timeout=3)
        require(rc in (0, -signal.SIGKILL), f'provider exit after export: {rc}')
        self.record('provider-retired', pid=self.provider.pid, rc=rc)
        # The reaped child was the only listener in this private /run.
        if ADDRESS.is_socket():
            ADDRESS.unlink()

    def exercise_reclaim(self):
        member = self.members['a']
        with member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 64 << 20)
        self.run('create-a', self.ctl_cmd('create', 'a', '--no-mount', '--file-devices', '--devices', member), 60)
        until(lambda: not ADDRESS.exists(), 28, 'creation provider did not retire')
        self.start_peer(False)
        self.mount('a', 'seed')
        verify, refusal = runpy.run_path(str(HERE / 'refill.py'))['exercise'](self, require)
        scrub = self.spawn('scrub-a', self.ctl_cmd('scrub', 'a', '--json'), pipe=True)
        raw, _ = scrub.communicate(timeout=120)
        require(scrub.returncode == 0, 'scrub failed')
        report = json.loads(raw)
        self.record('scrub', report=report)
        require(report['pass'] and report['blocks_clean'] == report['blocks_scanned'] > 0, 'unclean scrub')
        self.export_reclaim()
        self.start_peer(False)
        self.mount('a', 'cold')
        verify('read-only')
        self.export_reclaim()
        if refusal:
            raise RuntimeError(refusal)

    def execute(self):
        self.record('trial', case=self.case, width=self.width, binary=digest(self.ctl),
                    injector=None if self.reclaim_case else digest(LANE_GATE if self.lane_case else FAULT),
                    kernel=os.uname().release, allowed=sorted(os.sched_getaffinity(0)))
        if self.reclaim_case:
            return self.exercise_reclaim()
        self.run('compile-lane-gate', ['cc', '-std=c17', '-Wall', '-Wextra', '-Werror',
                                      '-o', self.work / 'lane-gate', LANE_GATE])
        if not self.lane_case:
            self.run('compile-gate', ['cc', '-std=c17', '-Wall', '-Wextra', '-Werror', '-fPIC',
                                      '-shared', '-o', self.work / 'fail.so', FAULT, '-ldl'])
        if self.case == 'explicit-slots':
            policy = RUN / 'worker-slots'
            policy.mkdir(mode=0o700)
            (policy / 'limit').write_text('3\n')
            for i in range(3):
                (policy / f'slot-{i}').touch(exist_ok=False)
        if self.trace_fuse:
            self.record('fuse-observer', source=digest(FUSE_OBSERVE))
            self.run('compile-fuse-observer', ['cc', '-std=c17', '-Wall', '-Wextra', '-Werror', '-fPIC',
                                              '-shared', '-o', self.work / 'fuse-observe.so', FUSE_OBSERVE])
        for k in self.roots:
            with self.members[k].open('xb') as member:
                member.truncate(256 << 20)
            self.run('create-' + k, self.ctl_cmd('create', k, '--no-mount', '--file-devices',
                                                '--devices', self.members[k]), 60)
        # Creation can launch an uninstrumented short-lived host. Wait for
        # that peer to relinquish its listener rather than racing registration.
        until(lambda: not ADDRESS.exists(), 28, 'creation provider did not retire')
        self.start_peer(not self.lane_case)
        self.original_pid = self.provider.pid
        for k in self.roots:
            self.mount(k, 'seed')
            if self.lane_case and k == 'a':
                self.mount_child(create=True)
                self.run('seed-c', self.client('seed', 'c'))
            self.run('seed-' + k, self.client('seed', k))
            if self.atime_policy:
                self.run('seed-atime-' + k, self.client('seed-atime', k))
            if self.case == 'primitive-slots':
                self.run('seed-primitive-' + k, self.client('seed-primitive', k), 40)
            self.export(k)
        require(not self.gate.exists(), 'marker armed during seed')
        for k in self.roots:
            self.mount(k, 'exercise')
        if self.lane_case:
            self.mount_child(ro=self.ro_sibling_case)
        self.snapshot('owners ready')
        if self.wb_case or self.atime_wb:
            changes = self.exercise_writeback_native()
        elif self.atime_policy:
            changes = self.exercise_hosted_atime()
        elif self.ro_sibling_case:
            changes = self.exercise_ro_sibling()
        elif self.sibling_case:
            changes = self.exercise_sibling_fsync()
        elif self.lane_case:
            require(self.owners['a'].pid != self.owners['b'].pid, 'not distinct Pool owners')
            cases = {'write': self.exercise_write_lane, 'read-vs-write': self.exercise_read_vs_write,
                     'sync-vs-input': self.exercise_sync_vs_input,
                     'auto-slots': self.exercise_roster, 'explicit-slots': self.exercise_roster,
                     'primitive-slots': self.exercise_primitive_roster}
            changes = cases.get(self.case, self.exercise_read_lane)()
            for k in 'b' if self.case == 'sync-vs-input' and self.width == 1 else 'ab':
                self.kill_owner(k)
        else:
            changes = self.exercise()
        self.record('expected-new', changes=changes)
        if self.provider.poll() is None:
            self.kill_service()
        for _, proc in self.processes:
            if proc.poll() is None:
                proc.wait(timeout=4)
        self.verify_cold(changes)
        if self.wb_case or self.atime_wb:
            # Reopen the protected WRITE cut, not just the image after
            # msync. Never let the second import consult the later member.
            original = self.members['a']
            original.rename(self.work / 'after-msync.img')
            self.mapped_cut.rename(original)
            self.sibling_cold_choice = self.mapped_choice
            self.verify_cold(changes)

    def verify_cold(self, changes):
        # Fresh service, new owner, new FUSE superblock. No old FUSE fd or
        # surviving import may provide bytes for this read-only comparison.
        # Only the killed, reaped peer can own this socket in this bind.
        if ADDRESS.is_socket():
            ADDRESS.unlink()
        self.start_peer(False)
        require(self.provider.pid != self.original_pid, 'provider pid reused')
        for k in self.roots:
            self.mount(k, 'cold')
            if self.single_pool:
                require(selectors(self.members[k]) == (self.sibling_cold_choice,) * 3,
                        'cold root mount did not retain the cut choice')
            self.run('verify-' + k, self.client('recover', k, *changes[k]))
            if self.lane_case and k == 'a':
                self.mount_child(ro=self.single_pool)
                self.run('verify-c', self.client('recover', 'c', *changes['c']))
                if self.single_pool:
                    require(selectors(self.members[k]) == (self.sibling_cold_choice,) * 3,
                            'cold child verification changed the cut choice')
            self.export(k)
        self.kill_service()
        self.record('verified-both')

    def finish(self):
        if self.bound:
            self.release.touch(exist_ok=True)
        for _, proc in reversed(self.processes):
            if proc.poll() is None:
                proc.kill()
        for _, proc in self.processes:
            proc.wait(timeout=4)
        for k in ('c' + self.roots if self.lane_case else self.roots):
            self.unmount(k)
        if self.bound:
            self.run('runtime-unbind', ['umount', '--', RUN.parent], 5)
        self.log.close()


MATRIX = [('close', 1), ('close', 2), ('sync', 1), ('sync', 2),
          ('service-cut', 1), ('owner-cut', 2), ('read-cold', 1), ('read-cold', 2),
          ('read-hot', 1), ('read-hot', 2), ('write', 1), ('write', 2), ('read-vs-write', 1),
          ('sync-vs-input', 1), ('sync-vs-input', 2),
          ('same-fsync-cut', 1), ('same-fsync-rejoin', 1), ('same-fsync-ordered', 1),
          ('same-fsync-reverse', 1), ('same-fsync-loss', 1),
          ('sibling-fsync-cut', 1), ('sibling-fsync-rejoin', 1), ('ro-sibling-held', 1), ('writeback-native', 1),
          ('auto-slots', 1), ('auto-slots', 2), ('explicit-slots', 1), ('explicit-slots', 2),
          ('primitive-slots', 2),
          ('read-atime-relatime', 1), ('read-atime-strict', 1),
          ('read-atime-noatime', 1), ('read-atime-wb', 1)]
PRESSURE = [('reclaim', 2), ('reclaim-live', 2), ('reclaim-reuse', 2)]


def isolated(args):
    require(os.readlink('/proc/self/ns/mnt') != args.parent_ns and os.getpid() == 1,
            'must be launched by the private namespace supervisor')
    require(not any(' shared:' in line.split(' - ')[0] for line in
                    Path('/proc/self/mountinfo').read_text().splitlines()), 'shared propagation')
    # Hide the guest runtime before creating any directories. Bind a new
    # runtime per trial; never remove a preexisting registration or lock.
    sp.run(['mount', '-t', 'tmpfs', '-o', 'mode=0755,nosuid,nodev,size=64M', 'tmpfs', '/run'],
           check=True, timeout=5)
    # The cache governor opens tidefs relative to /run with RESOLVE_NO_XDEV.
    # Bind the complete private anchor to preserve ordinary admission.
    for case, width in (MATRIX + PRESSURE if args.only else MATRIX):
        if args.only and args.only != f'{case}-{width}':
            continue
        directory = Path(tempfile.mkdtemp(prefix=f'{case}-{width}-', dir=args.scratch))
        print(f'case={case} width={width} evidence={directory}', flush=True)
        trial = Trial(args, case, width, directory)
        try:
            trial.run('runtime-bind', ['mount', '--bind', trial.runtime.parent, RUN.parent], 5)
            trial.bound = True
            require(RUN.samefile(trial.runtime), 'private runtime not installed')
            trial.execute()
        except BaseException:
            (directory / 'failure.txt').write_text(traceback.format_exc())
            try:
                trial.snapshot('exception before cleanup')
            except Exception:
                (directory / 'capture-error.txt').write_text(traceback.format_exc())
            raise
        finally:
            trial.finish()
        (directory / 'PASS').touch(exist_ok=False)
        print(f'passed {case}-{width}', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('ctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--disposable-guest', action='store_true', required=True)
    parser.add_argument('--only', choices=[f'{case}-{width}' for case, width in MATRIX + PRESSURE])
    parser.add_argument('--parent-ns', help=argparse.SUPPRESS)
    args = parser.parse_args()
    require(sys.platform == 'linux' and os.geteuid() == 0 and sys.version_info >= (3, 11),
            'need a disposable root Linux guest with Python 3.11+')
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(PATH=SYSTEM, LC_ALL='C')
    args.ctl = args.ctl.resolve(strict=True)
    args.scratch = args.scratch.resolve(strict=True)
    for path in (args.ctl, args.scratch, HERE):
        require(not path.is_relative_to('/run') and not re.search(r'[\s\\,:]', str(path)),
                f'unsupported path: {path}')
    require(args.scratch.is_dir() and args.scratch.stat().st_uid == 0
            and not args.scratch.stat().st_mode & 0o022 and args.scratch != Path('/'),
            'use a root-owned private scratch parent')
    require(args.ctl.is_file() and os.access(args.ctl, os.X_OK)
            and not str(args.ctl).startswith(('/bin/', '/sbin/', '/usr/', '/opt/')),
            'supply a staged non-installed CLI, not a system binary')
    require(stat.S_ISCHR(os.stat('/dev/fuse').st_mode), 'need /dev/fuse')
    require(len(os.sched_getaffinity(0)) >= 4, 'need four effective CPUs')
    if args.parent_ns:
        isolated(args)
        return
    require(not RUN.exists() and not RUN.is_symlink() and not ADDRESS.exists(),
            'disposable guest must have no existing runtime')
    require(not any(' - fuse tidefs ' in line for line in Path('/proc/self/mountinfo').read_text().splitlines()),
            'guest has live mounts')
    require(shutil.disk_usage(args.scratch).free >= 4 * (1 << 30), 'need at least 4 GiB free scratch')
    # PID 1's death also removes orphaned auto-launchers. Keep the supervisor
    # outside the mount namespace; never search for processes by a product name.
    args2 = ['unshare', '--mount', '--propagation', 'private', '--pid', '--fork', '--mount-proc',
             '--kill-child=KILL', '--', sys.executable, '-I', '-B', Path(__file__).resolve(),
             args.ctl, args.scratch, '--disposable-guest', '--parent-ns', os.readlink('/proc/self/ns/mnt')]
    if args.only:
        args2.extend(['--only', args.only])
    with sp.Popen(args2, start_new_session=True) as child:
        try:
            timeout = 600 if args.only and args.only.startswith('reclaim-') else 300
            rc = child.wait(timeout=timeout if args.only else 2100)
        finally:
            if child.poll() is None:
                child.kill()
        require(rc == 0, f'private controller exited {rc}; preserve trial directory')


if __name__ == '__main__':
    main()
