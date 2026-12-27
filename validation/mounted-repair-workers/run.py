#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
from contextlib import nullcontext
import hashlib
import json
import mmap
import os
from pathlib import Path
import runpy
import secrets
import signal
import subprocess as sp
import stat
import sys
import tempfile
import time

parser = argparse.ArgumentParser()
parser.add_argument('binary', type=Path)
parser.add_argument('expected_threads', type=int, choices=[0, 2], nargs='?',
                    help='also assert the number of verification workers after repair')
parser.add_argument('--host-install', action='store_true',
                    help='require an exact target pwrite on the private provider Scrub lane')
parser.add_argument('--disposable-guest', action='store_true')
parser.add_argument('--scratch', type=Path, help='root-owned evidence directory for hosted cases')
parser.add_argument('--parent-ns', help=argparse.SUPPRESS)
cuts = parser.add_mutually_exclusive_group()
cuts.add_argument('--cut-at-install', action='store_true',
                  help='kill the private provider at Scrub pwrite entry, before target modification')
cuts.add_argument('--cut-before-receipt', action='store_true',
                  help='kill the owner after the repaired target sync and before receipt publication')
cuts.add_argument('--cut-after-first-receipt-sync', action='store_true',
                  help='kill the owner after syncing exactly one replacement receipt copy')
cuts.add_argument('--cut-during-recovery', action='store_true',
                  help='cut first with split receipts, then cut import as it syncs the missing copy')
args = parser.parse_args()
cut_after_sync = args.cut_after_first_receipt_sync or args.cut_during_recovery
receipt_cut = args.cut_before_receipt or cut_after_sync
cut_requested = receipt_cut or args.cut_at_install
if cut_requested and args.expected_threads is not None:
    parser.error('worker sampling requires an uninterrupted repair')
ctl = args.binary.resolve(strict=True)
RUNTIME = Path('/run/tidefs')
LISTENER = RUNTIME / 'host-io/register'
SYSTEM = '/usr/sbin:/usr/bin:/sbin:/bin'
if args.cut_at_install and not args.host_install:
    parser.error('--cut-at-install requires --host-install')
if args.parent_ns and not args.host_install:
    parser.error('namespace marker is only for hosted cases')
if args.host_install:
    if not args.disposable_guest or args.scratch is None:
        parser.error('hosted cases require --disposable-guest and --scratch')
    assert sys.platform == 'linux' and os.geteuid() == 0
    assert stat.S_ISCHR(os.stat('/dev/fuse').st_mode)
    assert len(os.sched_getaffinity(0)) >= 2, 'need two effective provider CPUs'
    args.scratch = args.scratch.resolve(strict=True)
    scratch_meta = args.scratch.stat()
    assert (args.scratch != Path('/') and not args.scratch.is_relative_to('/run')
            and args.scratch.is_dir() and scratch_meta.st_uid == 0 and not scratch_meta.st_mode & 0o022)
    assert ctl.is_file() and os.access(ctl, os.X_OK) and not ctl.is_relative_to('/run')
    assert all(not any(ch.isspace() for ch in str(path))
               for path in (ctl, args.scratch, Path(__file__).resolve()))
    os.umask(0o077)
    if args.parent_ns is None:
        assert not RUNTIME.exists() and not RUNTIME.is_symlink(), 'guest already has a TideFS runtime'
        assert not any(' - fuse tidefs ' in line for line in Path('/proc/self/mountinfo').read_text().splitlines())
        sp.run(['unshare', '--mount', '--propagation', 'private', '--pid', '--fork', '--mount-proc',
                '--kill-child=KILL', '--', sys.executable, '-I', '-B', Path(__file__).resolve(),
                *sys.argv[1:], '--parent-ns', os.readlink('/proc/self/ns/mnt')],
               check=True, timeout=360, env=dict(PATH=SYSTEM, LC_ALL='C'))
        raise SystemExit(0)
    assert os.getpid() == 1 and os.readlink('/proc/self/ns/mnt') != args.parent_ns
    assert not any(' shared:' in line.split(' - ')[0] for line in Path('/proc/self/mountinfo').read_text().splitlines())
    sp.run(['mount', '-t', 'tmpfs', '-o', 'mode=0755,nosuid,nodev,size=64M', 'tmpfs', '/run'],
           check=True, timeout=5)
    RUNTIME.mkdir(mode=0o755)
    gate_source = Path(__file__).resolve().parents[1] / 'mounted-host-capacity'
    gate_tools = runpy.run_path(str(gate_source / 'run.py'))
    environment = dict(PATH=SYSTEM, LC_ALL='C')
else:
    environment = dict(os.environ)
env = dict(environment, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
chunk = 128 << 10
payload = hashlib.shake_256(b'tidefs mounted repair worker fixture').digest(8 * chunk)
workspace = (nullcontext(tempfile.mkdtemp(prefix='hosted-repair-', dir=args.scratch))
             if args.host_install else tempfile.TemporaryDirectory(prefix='tidefs-repair-wave-'))
with workspace as scratch:
    scratch = Path(scratch)
    if args.host_install:
        print(f'repair evidence: {scratch}', flush=True)
        env.update(HOME=str(scratch), TMPDIR=str(scratch))
    name = 'qarep' + secrets.token_hex(4)
    members = [scratch / f'member-{n}' for n in range(2)]
    mount = scratch / 'mnt'
    mount.mkdir()
    log = scratch / 'mount.log'
    for member in members:
        with member.open('xb') as f:
            f.truncate(128 << 20)
    child = None
    repair_client = None
    host_trial = None
    owner_env = env
    arm = scratch / 'armed-key'
    ready = scratch / 'ready-generation'
    if receipt_cut:
        library = scratch / 'repair-cut.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', library, Path(__file__).with_name('cut.c'), '-ldl'], check=True, timeout=30)
        owner_env = dict(env, LD_PRELOAD=str(library), TIDEFS_REPAIR_ARM=str(arm),
                         TIDEFS_REPAIR_READY=str(ready), TIDEFS_REPAIR_FIRST_MEMBER=str(members[0]),
                         TIDEFS_REPAIR_SECOND_MEMBER=str(members[1]))
        if cut_after_sync:
            owner_env['TIDEFS_REPAIR_CUT_AFTER_SYNC'] = '1'

    def cli(*row, code=0):
        # Status may explicitly ask for retry while the owner rejoins
        # maintenance. Never retry a mutation or accept a stale report.
        deadline = time.monotonic() + 5
        while True:
            p = sp.run([ctl, *row], env=env, text=True, capture_output=True, timeout=60)
            if host_trial is not None:
                host_trial.record('cli', argv=list(map(str, row)), rc=p.returncode, stdout=p.stdout, stderr=p.stderr)
            if (host_trial is None or row != ('pool', 'status', name, '--json')
                    or p.returncode != 1 or time.monotonic() >= deadline):
                break
            refusal = json.loads(p.stdout)
            if (refusal.get('kind') != 'owner_busy' or refusal.get('retryable') is not True
                    or refusal.get('pool_name') != name or refusal.get('status_facts_accepted') is not False):
                break
            time.sleep(.025)
        assert p.returncode == code, (row, p.returncode, p.stderr, p.stdout)
        return json.loads(p.stdout) if '--json' in row else p.stdout

    def mounted():
        return sp.run(['findmnt','-rn','-M',mount],stdout=sp.DEVNULL,timeout=8).returncode == 0

    def start_import(*flags, import_env):
        global child
        with log.open('wb') as out:
            child = sp.Popen([ctl, 'pool', 'import', name, '--foreground', '--mountpoint', mount, *flags, '--devices', *members],
                              stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=import_env)

    def mount_pool(*flags, refusal=None, import_env=env):
        start_import(*flags, import_env=import_env)
        if refusal:
            assert child.wait(timeout=15) != 0 and not mounted()
            assert refusal in log.read_text(), log.read_text()
            return
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and child.poll() is None:
            if mounted():
                try:
                    if host_trial is None:
                        cli('pool','status',name)
                    else:
                        host_status()
                    return
                except AssertionError:
                    pass
            time.sleep(.025)
        raise AssertionError(log.read_text())

    class HostedTrial:
        width = 1

        def __init__(self):
            self.work = scratch
            self.provider = None
            self.tracers = []
            self.serial = 0
            sp.run(['cc', '-std=c17', '-Wall', '-Wextra', '-Werror', '-o',
                    scratch / 'lane-gate', gate_source / 'lane_gate.c'], check=True, timeout=30)

        def record(self, event, **info):
            with (scratch / 'host-events.jsonl').open('a') as out:
                print(json.dumps(dict(event=event, time=time.monotonic_ns(), **info)), file=out)

        def spawn(self, label, cmd, *, pipe):
            assert pipe
            with (scratch / f'{label}.log').open('wb') as out:
                proc = sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, stderr=out, env=env)
            self.tracers.append(proc)
            return proc

        def worker_ids(self, lane):
            return {tid for tid, task in gate_tools['tasks'](self.provider.pid).items()
                    if task['comm'] == ('tidefs-' + lane)[:15]}

        def start(self):
            assert not LISTENER.exists() and not LISTENER.is_symlink()
            self.serial += 1
            stub = ('import os,sys; os.sched_setaffinity(0,set(map(int,sys.argv[2:]))); '
                    'os.execve(sys.argv[1],["tidefs-io"],dict(os.environ))')
            with (scratch / f'provider-{self.serial}.log').open('wb') as out:
                self.provider = sp.Popen([sys.executable, '-I', '-B', '-c', stub, ctl,
                                          *map(str, sorted(os.sched_getaffinity(0))[:2])],
                                         env=env, stdin=sp.DEVNULL, stdout=out, stderr=out)
            def ready():
                assert self.provider.poll() is None, 'private provider stopped before registration'
                return (LISTENER.is_socket() and Path(f'/proc/{self.provider.pid}/exe').samefile(ctl)
                        and len(self.worker_ids('Scrub')) == self.width)
            gate_tools['until'](ready, 5, 'private provider and Scrub width')
            self.record('provider', pid=self.provider.pid, scrub_workers=sorted(self.worker_ids('Scrub')))

        def stop(self):
            if self.provider is None:
                return
            if self.provider.poll() is None:
                self.provider.kill()
            assert self.provider.wait(timeout=10) == -signal.SIGKILL
            # Only the reaped foreground test provider owned this private pathname.
            if LISTENER.is_socket():
                LISTENER.unlink()
            self.provider = None

        def finish(self):
            self.stop()
            for tracer in self.tracers:
                if tracer.poll() is None:
                    tracer.kill()
                tracer.communicate(timeout=5)

    def host_status():
        row = cli('pool', 'status', name, '--json')
        assert row['pid'] == child.pid and row['mountpoint'] == str(mount), row
        host = row['host_io']
        assert host['provider_pid'] == host_trial.provider.pid and not host['lost'], row
        host_trial.record('status', status=row)
        return host

    def wait_for_receipt_cut(client=None):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and child.poll() is None and (client is None or client.poll() is None):
            if ready.exists():
                generation = ready.read_bytes()
                if len(generation) == 8:
                    return int.from_bytes(generation, 'little')
            time.sleep(.025)
        detail = client.communicate(timeout=3) if client is not None and client.poll() is not None else ()
        raise AssertionError(('owner did not reach the receipt cut', detail))

    def kill_owner(*, receipt_marker=True):
        child.kill()
        assert child.wait(timeout=10) == -signal.SIGKILL
        if receipt_marker:
            arm.unlink()
            ready.unlink()

    def export_pool():
        cli('pool','export',name)
        assert child.wait(timeout=15) == 0
        assert not mounted()

    def threads():
        result = []
        for entry in Path(f'/proc/{child.pid}/task').glob('*/comm'):
            try:
                label = entry.read_text().strip()
            except FileNotFoundError:
                continue
            if label.startswith('tidefs-scrub-'):
                result.append(label)
        return sorted(result)

    def media_hashes():
        result = []
        for member in members:
            with member.open('rb') as f:
                result.append(hashlib.file_digest(f, 'sha256').hexdigest())
        return result

    needle = payload[chunk + 633:chunk + 697]

    def payload_record(member, *, absent=False):
        with member.open('rb') as f, mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ) as media:
            pos = media.find(needle)
            if absent:
                assert pos == -1, ('unexpected clean target bytes', member, pos)
                return
            assert pos >= 0 and media.find(needle, pos + 1) == -1, member
            header = media.rfind(b'VLOSREC1', max(0, pos - 4096), pos - 96)
            assert header >= 0, (member, pos)
            return pos, media[header+56:header+88]

    def receipt_records(member, object_key):
        signature = b'TFSPRC3\0' + object_key
        records = []
        with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            pos = media.find(signature)
            while pos >= 0:
                header = pos - 96
                if header >= 0 and media[header:header+8] == b'VLOSREC1':
                    # Ordinary object receipt, not a prepared canonical root.
                    assert not media[header+15]
                    length = int.from_bytes(media[header+24:header+32], 'little')
                    assert 56 <= length <= len(media) - pos
                    records.append(media[pos:pos+length])
                pos = media.find(signature, pos + len(signature))
        assert records, member
        return records

    def receipt_generation(record):
        return int.from_bytes(record[48:56], 'little')

    def start_repair():
        return sp.Popen([ctl, 'pool', 'repair', name, '--json'], env=env,
                        stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.PIPE)

    def collect_repair(client, *, success):
        out, err = client.communicate(timeout=30)
        if host_trial is not None:
            host_trial.record('repair-reply', rc=client.returncode,
                              stdout=out.decode(errors='replace'), stderr=err.decode(errors='replace'))
        assert (client.returncode == 0) == success, (client.returncode, out, err)
        return json.loads(out) if success else None

    def hosted_install_gate():
        # Arm both original member inodes: a write to the clean member is
        # not a pass and cannot masquerade as the selected target.
        return gate_tools['WorkerGate'](host_trial, 'Scrub', 'w', *members)

    def inspect_held_install(gate, client, target, predecessor):
        offset, length = gate.arrived(target=1)
        assert client.poll() is None, 'repair replied before target write'
        assert 96 < length <= 512 << 10 and offset + length <= members[1].stat().st_size
        assert not offset <= target[0] < offset + length, 'replacement would overwrite the old birth'
        with members[1].open('rb', buffering=0) as f:
            before = os.pread(f.fileno(), length, offset)
        assert len(before) == length and needle not in before
        assert [receipt_records(member, target[1]) for member in members] == predecessor
        gate.still_held()
        assert client.poll() is None, 'repair acknowledged a held install'
        host_trial.record('install-held', offset=offset, length=length, key=target[1].hex())
        return offset, length, before

    def require_installed_target(span, target):
        offset, length, old_bytes = span
        moved = payload_record(members[1])
        assert moved[1] == target[1] and moved[0] != target[0]
        assert offset + 96 <= moved[0] and moved[0] + len(needle) <= offset + length, (span[:2], moved)
        with members[1].open('rb', buffering=0) as f:
            installed = os.pread(f.fileno(), length, offset)
        assert installed != old_bytes and installed.startswith(b'VLOSREC1') and installed[56:88] == target[1]
        return moved

    def damage(member, pos):
        with member.open('r+b', buffering=0) as f:
            assert os.pread(f.fileno(), len(needle), pos) == needle
            assert os.pwrite(f.fileno(), bytes([needle[0] ^ 0x80]), pos) == 1
            os.fsync(f.fileno())

    try:
        cli('pool','create',name,'--file-devices','--no-mount','--redundancy','replicated=2','--devices',*members)
        if args.host_install:
            # Pool create may briefly launch a provider. Wait until it retires
            # before admitting only the staged binary's explicit private child.
            gate_tools['until'](lambda: not LISTENER.exists(), 28, 'creation provider did not retire')
            host_trial = HostedTrial()
            host_trial.start()
        mount_pool(import_env=owner_env)
        filename = mount / 'content'
        with filename.open('xb') as f:
            assert f.write(payload) == len(payload)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(mount,os.O_DIRECTORY|os.O_RDONLY)
        try: os.fsync(fd)
        finally: os.close(fd)
        cli('snapshot','create',name+'@before')
        # Join the writer that created the baseline. Hash the members under a
        # fresh owner with no queued file or snapshot work from the setup.
        export_pool()
        mount_pool(import_env=owner_env)
        assert not threads()
        # A fresh writable import can finish its own housekeeping after
        # mount readiness. Establish a stable baseline *before* issuing the
        # first repair; any change across either clean check still fails.
        before_clean = media_hashes()
        if host_trial is not None:
            deadline = time.monotonic() + 10
            while True:
                current = media_hashes()
                if current == before_clean:
                    break
                assert time.monotonic() < deadline, 'writable import never settled'
                before_clean = current
        clean = cli('pool','repair',name,'--json',code=1)
        assert clean.get('state_source') == 'live-owner' and not clean['repair_attempted'], clean
        assert clean['refusal']['code'] == 'no-repair-needed' and clean['initial_scrub']['pass'], clean
        assert not threads() and media_hashes() == before_clean
        source = payload_record(members[0])
        target = payload_record(members[1])
        assert source[1] == target[1]
        damage(members[1], target[0])
        damaged = media_hashes()
        assert damaged[0] == before_clean[0] and damaged[1] != before_clean[1]
        scrub = cli('pool','scrub',name,'--json',code=1)
        assert not scrub['pass'] and not scrub['repair_attempted'], scrub
        assert not threads() and media_hashes() == damaged
        start = time.monotonic()
        cut = {}
        if args.host_install or cut_requested:
            before = [receipt_records(member, target[1]) for member in members]
            assert before[0] == before[1], before
        if args.host_install:
            initial_scrub_terminal = host_status()['lanes']['scrub']['terminal']
            if receipt_cut:
                arm.write_bytes(target[1])
            gate = hosted_install_gate()
            repair_client = start_repair()
            span = inspect_held_install(gate, repair_client, target, before)
            if not args.cut_at_install:
                gate.release()

        if args.cut_at_install:
            # pwrite has not entered the kernel. Kill the provider, not the
            # tracer (which uses EXITKILL only for unexpected disappearance).
            host_trial.stop()
            collect_repair(repair_client, success=False)
            assert child.poll() is None, 'provider cut killed the live owner'
            kill_owner(receipt_marker=False)
            sp.run(['umount', mount], check=True, timeout=10)
            with members[1].open('rb', buffering=0) as f:
                assert os.pread(f.fileno(), span[1], span[0]) == span[2], 'pre-entry cut changed target range'
            assert payload_record(members[0]) == source
            payload_record(members[1], absent=True)
            assert [receipt_records(member, target[1]) for member in members] == before
            cut['replacement_copies_before_recovery'] = []
            cut['predecessor_receipt_generation'] = receipt_generation(before[0][-1])
            host_trial.start()
            pending = media_hashes()
            mount_pool('--read-only', refusal='read-only open refuses an unfinished replicated repair transition')
            assert media_hashes() == pending
            mount_pool()
            assert filename.read_bytes() == payload and payload_record(members[0]) == source
            moved = payload_record(members[1])
            assert moved[1] == target[1] and moved[0] != target[0]
            after = [receipt_records(member, target[1]) for member in members]
            for i, prefix in enumerate(before):
                assert after[i][:len(prefix)] == prefix and len(after[i]) == len(prefix) + 1
            assert after[0][-1] == after[1][-1]
            assert receipt_generation(after[0][-1]) > cut['predecessor_receipt_generation']
            cut['recovered_target_offset'] = moved[0]
            cut['recovered_receipt_generation'] = receipt_generation(after[0][-1])
            elapsed = (time.monotonic() - start) * 1000
            labels = threads()
        elif receipt_cut:
            if not args.host_install:
                arm.write_bytes(target[1])
                repair_client = start_repair()
            replacement = wait_for_receipt_cut(repair_client)
            cut['attempted_receipt_generation'] = replacement
            assert replacement > max(map(receipt_generation, before[0]))
            kill_owner()
            collect_repair(repair_client, success=False)
            assert mounted()
            sp.run(['umount', mount], check=True, timeout=10)
            if host_trial is not None:
                repaired_target = require_installed_target(span, target)
                host_trial.stop()
                host_trial.start()
            else:
                repaired_target = payload_record(members[1])
            assert repaired_target[1] == target[1] and repaired_target[0] != target[0]
            assert payload_record(members[0]) == source
            intermediate = [receipt_records(member, target[1]) for member in members]
            advanced = []
            for i in range(len(members)):
                if intermediate[i] == before[i]:
                    continue
                assert intermediate[i][:-1] == before[i]
                assert receipt_generation(intermediate[i][-1]) == replacement
                advanced.append(i)
            assert len(advanced) == int(cut_after_sync), advanced
            cut['replacement_copies_before_recovery'] = advanced
            cut['predecessor_receipt_generation'] = receipt_generation(before[0][-1])
            def check_nonwriting_refusal():
                pending = media_hashes()
                mount_pool('--read-only', refusal='read-only open refuses an unfinished replicated repair transition')
                assert media_hashes() == pending

            check_nonwriting_refusal()
            expected_record = intermediate[advanced[0]][-1] if advanced else None
            if args.cut_during_recovery:
                missing = 1 - advanced[0]
                recovery_env = dict(owner_env, TIDEFS_REPAIR_FIRST_MEMBER=str(members[missing]))
                del recovery_env['TIDEFS_REPAIR_SECOND_MEMBER']
                arm.write_bytes(target[1])
                start_import(import_env=recovery_env)
                assert wait_for_receipt_cut() == replacement
                assert not mounted(), 'recovery published a mount before convergence'
                kill_owner()
                assert not mounted()
                converged = [receipt_records(member, target[1]) for member in members]
                for i, prefix in enumerate(intermediate):
                    assert converged[i][:len(prefix)] == prefix
                    appended = converged[i][len(prefix):]
                    if i == missing:
                        assert appended == [expected_record]
                    else:
                        assert appended in ([], [expected_record])
                assert payload_record(members[0]) == source
                assert payload_record(members[1]) == repaired_target
                assert [rows[-1] for rows in converged] == [expected_record, expected_record]
                cut['replacement_copies_after_recovery_cut'] = [0, 1]
                check_nonwriting_refusal()
            mount_pool()
            assert filename.read_bytes() == payload and payload_record(members[1]) == repaired_target
            assert payload_record(members[0]) == source
            assert cli('pool','scrub',name,'--json')['pass']
            assert cli('snapshot','scrub',name+'@before','--json')['pass']
            after = [receipt_records(member, target[1]) for member in members]
            # Import can republish the identical receipt to a member that
            # already has it. Do not equate physical births with generations.
            if args.cut_during_recovery:
                assert after == converged, 'import republished already converged receipts'
            else:
                expected_record = expected_record or after[0][-1]
                for i, prefix in enumerate(intermediate):
                    assert after[i][:len(prefix)] == prefix
                    appended = after[i][len(prefix):]
                    if i in advanced:
                        assert appended in ([], [expected_record])
                    else:
                        assert appended == [expected_record]
                    assert after[i][-1] == expected_record
                assert receipt_generation(expected_record) == replacement
            cut['reused_repaired_target_offset'] = repaired_target[0]
            elapsed = (time.monotonic() - start) * 1000
            labels = threads()
        else:
            repair = (collect_repair(repair_client, success=True) if host_trial is not None
                      else cli('pool','repair',name,'--json'))
            elapsed = (time.monotonic()-start)*1000
            assert repair['state_source']=='live-owner' and repair['repair_completed'], repair
            assert repair['comparison']['classification']=='SingleReplicaCorruption', repair
            assert repair['clean_source']['device_index']==0 and repair['corrupt_target']['device_index']==1, repair
            assert repair['previous_receipt_generation'] < repair['replacement_receipt_generation'], repair
            assert repair['reconciled_current_manifest_count']==1 and repair['reconciled_snapshot_manifest_count']==1, repair
            assert repair['authenticated_root_published'] and repair['re_scrub']['pass'], repair
            if host_trial is not None:
                repaired_target = require_installed_target(span, target)
                assert payload_record(members[0]) == source
                assert host_status()['lanes']['scrub']['terminal'] > initial_scrub_terminal
                copies = [receipt_records(member, target[1]) for member in members]
                assert copies[0][-1] == copies[1][-1]
                assert receipt_generation(copies[0][-1]) == repair['replacement_receipt_generation']
                cut['hosted_target_offset'] = repaired_target[0]
            labels = threads()
            if args.expected_threads is not None:
                assert len(labels) == args.expected_threads, labels
        export_pool()
        if host_trial is not None:
            host_trial.stop()
            host_trial.start()
        mount_pool('--read-only')
        assert filename.read_bytes()==payload
        before_readonly = media_hashes()
        readonly = cli('pool','repair',name,'--json',code=1)
        assert readonly.get('state_source') == 'live-owner' and not readonly['repair_attempted'], readonly
        assert readonly['refusal']['code'] == 'read-only-owner', readonly
        assert media_hashes() == before_readonly and not threads()
        assert cli('pool','scrub',name,'--json')['pass']
        assert cli('snapshot','scrub',name+'@before','--json')['pass']
        if cut_requested or host_trial is not None:
            retained = scratch / 'retained'
            cli('snapshot', 'extract', name+'@before', 'content', '-o', retained)
            assert retained.read_bytes() == payload
        export_pool()
        print(json.dumps({'binary':ctl.name, 'repair_ms':round(elapsed,3), 'workers':labels,
                          'verified_bytes_after_reopen':len(payload), **cut}), flush=True)
    except Exception:
        if log.exists(): print(log.read_text(), flush=True)
        raise
    finally:
        if repair_client is not None and repair_client.poll() is None:
            repair_client.kill()
            repair_client.communicate(timeout=10)
        if child is not None and child.poll() is None:
            child.kill()
            child.wait(timeout=10)
        try:
            if mounted():
                sp.run(['umount',mount],check=True,timeout=10)
        finally:
            if host_trial is not None:
                host_trial.finish()
