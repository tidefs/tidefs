#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser()
parser.add_argument('binary', type=Path)
parser.add_argument('expected_threads', type=int, choices=[0, 2], nargs='?',
                    help='also assert the number of verification workers after repair')
cuts = parser.add_mutually_exclusive_group()
cuts.add_argument('--cut-before-receipt', action='store_true',
                  help='kill the owner after the repaired target sync and before receipt publication')
cuts.add_argument('--cut-after-first-receipt-sync', action='store_true',
                  help='kill the owner after syncing exactly one replacement receipt copy')
cuts.add_argument('--cut-during-recovery', action='store_true',
                  help='cut first with split receipts, then cut import as it syncs the missing copy')
args = parser.parse_args()
cut_after_sync = args.cut_after_first_receipt_sync or args.cut_during_recovery
cut_requested = args.cut_before_receipt or cut_after_sync
if cut_requested and args.expected_threads is not None:
    parser.error('worker sampling requires an uninterrupted repair')
ctl = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
chunk = 128 << 10
payload = hashlib.shake_256(b'tidefs mounted repair worker fixture').digest(8 * chunk)
with tempfile.TemporaryDirectory(prefix='tidefs-repair-wave-') as scratch:
    scratch = Path(scratch)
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
    owner_env = env
    arm = scratch / 'armed-key'
    ready = scratch / 'ready-generation'
    if cut_requested:
        library = scratch / 'repair-cut.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', library, Path(__file__).with_name('cut.c'), '-ldl'], check=True, timeout=30)
        owner_env = dict(env, LD_PRELOAD=str(library), TIDEFS_REPAIR_ARM=str(arm),
                         TIDEFS_REPAIR_READY=str(ready), TIDEFS_REPAIR_FIRST_MEMBER=str(members[0]),
                         TIDEFS_REPAIR_SECOND_MEMBER=str(members[1]))
        if cut_after_sync:
            owner_env['TIDEFS_REPAIR_CUT_AFTER_SYNC'] = '1'

    def cli(*row, code=0):
        p = sp.run([ctl, *row], env=env, text=True, capture_output=True, timeout=60)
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
                    cli('pool','status',name)
                    return
                except AssertionError:
                    pass
            time.sleep(.025)
        raise AssertionError(log.read_text())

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

    def kill_owner():
        child.kill()
        assert child.wait(timeout=10) == -signal.SIGKILL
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

    def payload_record(member):
        with member.open('rb') as f, mmap.mmap(f.fileno(),0,access=mmap.ACCESS_READ) as media:
            pos = media.find(needle)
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

    def damage(member, pos):
        with member.open('r+b', buffering=0) as f:
            assert os.pread(f.fileno(), len(needle), pos) == needle
            assert os.pwrite(f.fileno(), bytes([needle[0] ^ 0x80]), pos) == 1
            os.fsync(f.fileno())

    try:
        cli('pool','create',name,'--file-devices','--no-mount','--redundancy','replicated=2','--devices',*members)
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
        before_clean = media_hashes()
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
        if cut_requested:
            before = [receipt_records(member, target[1]) for member in members]
            assert before[0] == before[1], before
            arm.write_bytes(target[1])
            repair_client = sp.Popen([ctl, 'pool', 'repair', name, '--json'], env=env,
                                     stdout=sp.PIPE, stderr=sp.PIPE)
            replacement = wait_for_receipt_cut(repair_client)
            cut['attempted_receipt_generation'] = replacement
            assert replacement > max(map(receipt_generation, before[0]))
            kill_owner()
            repair_client.communicate(timeout=10)
            assert repair_client.returncode != 0, 'interrupted repair acknowledged'
            assert mounted()
            sp.run(['umount', mount], check=True, timeout=10)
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
            repair = cli('pool','repair',name,'--json')
            elapsed = (time.monotonic()-start)*1000
            assert repair['state_source']=='live-owner' and repair['repair_completed'], repair
            assert repair['comparison']['classification']=='SingleReplicaCorruption', repair
            assert repair['clean_source']['device_index']==0 and repair['corrupt_target']['device_index']==1, repair
            assert repair['previous_receipt_generation'] < repair['replacement_receipt_generation'], repair
            assert repair['reconciled_current_manifest_count']==1 and repair['reconciled_snapshot_manifest_count']==1, repair
            assert repair['authenticated_root_published'] and repair['re_scrub']['pass'], repair
            labels = threads()
            if args.expected_threads is not None:
                assert len(labels) == args.expected_threads, labels
        export_pool()
        mount_pool('--read-only')
        assert filename.read_bytes()==payload
        before_readonly = media_hashes()
        readonly = cli('pool','repair',name,'--json',code=1)
        assert readonly.get('state_source') == 'live-owner' and not readonly['repair_attempted'], readonly
        assert readonly['refusal']['code'] == 'read-only-owner', readonly
        assert media_hashes() == before_readonly and not threads()
        assert cli('pool','scrub',name,'--json')['pass']
        assert cli('snapshot','scrub',name+'@before','--json')['pass']
        if cut_requested:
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
        if mounted():
            sp.run(['umount',mount],check=True,timeout=10)
