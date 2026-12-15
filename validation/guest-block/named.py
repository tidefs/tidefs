#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise a named local volume from Linux ublk through a real guest and back."""
import argparse
import hashlib
import json
import os
import re
import secrets
import select
import subprocess as sp
import tempfile
from contextlib import ExitStack, contextmanager
from pathlib import Path
import runpy

RAW_CHOICE_BYTES = 216

HERE = Path(__file__).resolve().parent
HELPERS = runpy.run_path(str(HERE / 'reset.py'))
child, until, lines, qmp_reset = (HELPERS[n] for n in ('child', 'until', 'lines', 'qmp_reset'))
DISABLE, STOP, STOP_REPLY, REBIND = (HELPERS[n] for n in (
    'QUEUE_ENABLE_REQUEST', 'STOP_REQUEST', 'STOP_REPLY', 'NEW_RING'))
HOLD = 'guest-block hold-member-write'
RELEASE = 'guest-block release-member-write'
FLUSH = 'named block: write and Linux flush completed'
SUCCESSOR = 'named block: reset read exact; successor data completed'
BARRIER = 'named block: failed stable write returned EIO'
BLOCK = 4096


def run(opts, scratch):
    pool = 'guest' + secrets.token_hex(4)
    ds = pool + '/parent/volume'
    dest = opts.artifacts
    member = dest / 'member'
    with member.open('xb') as f:
        f.truncate(128 << 20)
    devices = ('--devices', member)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    probe, initrd = scratch / 'probe', scratch / 'guest.cpio.gz'
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            HERE / 'named.c', '-o', probe], check=True)
    with initrd.open('xb') as f:
        sp.run([HERE / 'mkinitrd.sh', opts.busybox], stdout=f, check=True,
               env=dict(env, TMPDIR=str(scratch), TIDEFS_TEST_GUEST_RESET=str(probe)))

    def ctl(*args, expected=0):
        p = sp.run([opts.cli, *args], env=env, text=True, capture_output=True, timeout=30)
        assert p.returncode == expected, (args, p)
        return p

    def digest():
        with member.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    def disk():
        p = sp.run([opts.cli, 'pool', 'status', pool, '--json'], env=env,
                   text=True, capture_output=True, timeout=8)
        if p.returncode == 0:
            for row in json.loads(p.stdout).get('block_attachments', []):
                if row['volume'] == 'parent/volume' and row.get('device'):
                    candidate = Path(row['device'])
                    if candidate.is_block_device():
                        return candidate
        return None

    @contextmanager
    def ublk(label, swap_path=False):
        with child([opts.cli, 'block', 'attach', ds, '--queue-depth', '8', *devices],
                   dest / (label + '.log'), env=env) as owner:
            until(disk, owner)
            dev = disk()
            assert dev is not None
            with ExitStack() as custody:
                if swap_path:
                    custody.enter_context(replaced_path(label))
                try:
                    yield dev
                finally:
                    ctl('pool', 'export', pool)
                    assert owner.wait(timeout=20) == 0 and not dev.exists()

    @contextmanager
    def replaced_path(label):
        held = member.with_suffix('.held')
        member.rename(held)
        poison = b'not the admitted member' * 4096
        try:
            member.write_bytes(poison)
            yield
            assert member.read_bytes() == poison, label
            print('NAMED-BLOCK-HELD-EXPORT', label, flush=True)
        finally:
            member.unlink(missing_ok=True)
            held.rename(member)

    def boot(sock, mode, qmp):
        qemu = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm,memory-backend=ram',
                '-cpu', 'host', '-nodefaults', '-no-user-config', '-m', '256M',
                '-object', 'memory-backend-memfd,id=ram,size=256M,share=on',
                '-display', 'none', '-monitor', 'none', '-nic', 'none', '-serial', 'stdio',
                '-kernel', opts.kernel, '-initrd', initrd,
                '-append', f'console=ttyS0 rdinit=/init panic=-1 loglevel=3 tidefs_probe={mode}',
                '-chardev', f'socket,id=tide,path={sock}', '-device',
                'vhost-user-blk-pci,chardev=tide,num-queues=1,queue-size=128,disable-legacy=on']
        if opts.inflight:
            qemu += ['-trace', 'enable=vhost_user_write', '-trace', 'enable=vhost_user_read']
        return ([*qemu, '-qmp', f'unix:{qmp},server=on,wait=off'] if qmp
                else [*qemu, '-no-reboot'])

    def serve(name, sock):
        return [opts.cli, 'block', 'guest', name, '--socket', sock, *devices]

    def vm(label, readonly):
        sock, other = scratch / 'block.sock', scratch / 'other.sock'
        late = not readonly and opts.failed_selector
        failure = not readonly and (opts.failed_barrier or late)
        held = not readonly and opts.inflight
        control = None if readonly or failure else scratch / 'qmp'
        owner_env = env.copy()
        if failure or held:
            shim = scratch / 'hold-write.so'
            sp.run(['cc', '-shared', '-fPIC', '-Wextra', '-Wall', '-Werror',
                    HERE / 'hold-write.c', '-ldl', '-o', shim], check=True)
            owner_env.update(LD_PRELOAD=str(shim), TIDEFS_TEST_GUEST_MEMBER=str(member),
                             TIDEFS_TEST_GUEST_NAMED='1')
            if held:
                gate = scratch / 'hold'
                os.mkfifo(gate, 0o600)
                owner_env['TIDEFS_TEST_GUEST_WRITE_GATE'] = str(gate)
            if late:
                owner_env['TIDEFS_TEST_GUEST_FAIL_SECOND_RECEIPT'] = '1'
            elif failure:
                owner_env['TIDEFS_TEST_GUEST_FAIL_PAYLOAD_SYNC'] = '1'
        owner_log = dest / (label + '.log')
        console = dest / (label + '.console')
        with child(serve(ds, sock), owner_log, env=owner_env) as owner, ExitStack() as custody:
            until(sock.is_socket, owner)
            conflict = ctl(*serve(ds, other)[1:], expected=1)
            assert 'already imported' in conflict.stderr.lower() and not other.exists(), conflict
            if opts.replace_member_path and not readonly:
                custody.enter_context(replaced_path(label))
            mode = ('named-ro' if readonly else 'named-failed-barrier' if failure
                    else 'named-inflight' if held else 'named-rw')
            with child(boot(sock, mode, control), console) as guest:
                if readonly:
                    assert guest.wait(timeout=45) == 0
                    assert 'named block: readonly and exact' in lines(console)
                    assert 'guest-block probe exit=0' in lines(console)
                elif failure:
                    assert guest.wait(timeout=30) == 0
                    events = [line for line in lines(console) if line.startswith('named block:')]
                    assert events == [FLUSH, BARRIER], events
                    assert 'guest-block probe exit=0' in lines(console), console
                else:
                    until(lambda: FLUSH in lines(console), guest, owner)
                    release = None
                    if held:
                        until(lambda: HOLD in lines(owner_log), guest, owner)
                        before_reset = len(lines(console))

                        def release(qmp, log):
                            until(lambda: DISABLE in lines(console)[before_reset:], guest, owner)
                            while_held = lines(console)[before_reset:]
                            if (STOP_REPLY in while_held or REBIND in while_held
                                    or select.select([qmp], [], [], 0.1)[0]):
                                raise RuntimeError('reset or rebind progressed with the old write held')
                            print('old queue disabled while the named write was held', file=log, flush=True)
                            with os.fdopen(os.open(gate, os.O_WRONLY | os.O_NONBLOCK), 'wb') as f:
                                f.write(b'x')

                    with qmp_reset(control, dest / 'reset.log', release) as quit_vm:
                        until(lambda: SUCCESSOR in lines(console), guest, owner)
                        history = lines(console)
                        events = [line for line in history if line.startswith('named block:')]
                        assert events == [FLUSH, SUCCESSOR], events
                        if held:
                            stop = history.index(STOP, before_reset)
                            reply = history.index(STOP_REPLY, stop + 1)
                            rebind = history.index(REBIND, reply + 1)
                            assert history.index(REBIND, before_reset) == rebind < history.index(SUCCESSOR)
                            assert lines(owner_log) == [HOLD, RELEASE], owner_log
                        quit_vm()
                        assert guest.wait(timeout=15) == 0
            assert owner.wait(timeout=15) == (1 if failure else 0) and not sock.exists()
            if failure:
                observations = lines(owner_log)
                if late:
                    first, second = [line for line in observations if line.startswith('guest-block ')]
                    written = re.fullmatch(r'guest-block verified-first-receipt offset=(\d+) generation=(\d+)', first)
                    failed = re.fullmatch(r'guest-block fail-second-receipt offset=(\d+) generation=(\d+)', second)
                    assert written and failed, observations
                    a, b = int(written[1]), int(failed[1])
                    assert {a, b} == {282624, 286720} and written[2] == failed[2], observations
                    with member.open('rb', buffering=0) as f:
                        copies = [os.pread(f.fileno(), RAW_CHOICE_BYTES, offset) for offset in (a, b)]
                    generations = [int.from_bytes(copy[:8], 'little') for copy in copies]
                    assert generations == [int(written[2]), int(written[2]) - 1], generations
                    (dest / 'receipt-generations.json').write_text(json.dumps(generations) + '\n')
                else:
                    [armed] = [line for line in observations if line.startswith('guest-block ')]
                    marker = re.fullmatch(r'guest-block armed member sync EIO after payload generation=(\d+)', armed)
                    assert marker, observations
                    with member.open('rb', buffering=0) as f:
                        copies = [os.pread(f.fileno(), RAW_CHOICE_BYTES, offset) for offset in (282624, 286720, 290816)]
                    generations = [int.from_bytes(copy[:8], 'little') for copy in copies]
                    predecessor = int(marker[1])
                    assert copies[0] == copies[1] and generations == [predecessor, predecessor, predecessor + 1], generations
                    (dest / 'receipt-generations.json').write_text(json.dumps(generations) + '\n')
                assert any('canonical write barrier failed; Pool requires recovery' in line for line in observations), observations
                status = json.loads(ctl('pool', 'status', pool, '--json', *devices, expected=1).stdout)
                assert status['state'] == 'ACTIVE' and status['owner_required'] is True, status
                (dest / 'owner-lost.json').write_text(json.dumps(status, indent=2) + '\n')

    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *devices)
    ctl('filesystem', 'create', pool + '/parent', '--no-mount', *devices)
    ctl('volume', 'create', ds, '--size', str(8 << 20), *devices)
    with ublk('host-seed', opts.replace_member_path) as dev, dev.open('r+b', buffering=0) as f:
        assert os.pwrite(f.fileno(), b'A' * BLOCK, BLOCK) == BLOCK
        os.fsync(f.fileno())
    before = digest()
    bad = scratch / 'invalid.sock'
    refused = ctl(*serve(pool + '/absent', bad)[1:], expected=1)
    assert 'dataset not found in catalog' in refused.stderr and not bad.exists() and digest() == before, refused
    modes = (('direct', 'volume', ds), ('inherited', 'filesystem', pool + '/parent'))
    for label, kind, name in (() if opts.inflight or opts.failed_barrier or opts.failed_selector else modes):
        ctl(kind, 'set', name, 'access.readonly=on', *devices)
        before = digest()
        vm(label, True)
        with ublk(label + '-host-ro') as dev, dev.open('rb', buffering=0) as f:
            assert Path('/sys/class/block', dev.name, 'ro').read_text().strip() == '1'
            expected = bytearray(8 << 20)
            expected[BLOCK:2 * BLOCK] = b'A' * BLOCK
            assert f.read(len(expected)) == expected, label
        assert digest() == before, label
        ctl(kind, 'set', name, 'access.readonly=-', *devices)
        print('NAMED-GUEST-READONLY', label, flush=True)
    vm('writer', False)
    with ublk('host-reopen') as dev, dev.open('rb', buffering=0) as f:
        expected = bytearray(8 << 20)
        for n, byte in ((1, ord('A')), (2, ord('B')), (3, 0 if opts.failed_barrier or opts.failed_selector else ord('C')),
                        (4, 0xcb if opts.inflight or opts.failed_selector else 0)):
            expected[n * BLOCK:(n + 1) * BLOCK] = bytes([byte]) * BLOCK
        got = hashlib.sha256(f.read(len(expected))).hexdigest()
        want = hashlib.sha256(expected).hexdigest()
        assert got == want, (got, want)
        (dest / 'reopened.sha256').write_text(got + '\n')
    print('NAMED-GUEST-SELECTOR-EIO-AND-SUCCESSOR-RECOVERY-PASS' if opts.failed_selector else
          'NAMED-GUEST-BARRIER-EIO-AND-RECOVERY-PASS' if opts.failed_barrier else
          'NAMED-GUEST-INFLIGHT-RESET-AND-UBLK-HANDBACK-PASS' if opts.inflight else
          'NAMED-GUEST-RESET-AND-UBLK-HANDBACK-PASS', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'kernel', 'busybox', 'artifacts'):
        parser.add_argument(arg, type=Path)
    faults = parser.add_mutually_exclusive_group()
    faults.add_argument('--inflight', action='store_true', help='reset while the second write is held')
    faults.add_argument('--failed-barrier', action='store_true', help='fail the member sync after writing the second payload')
    faults.add_argument('--failed-selector', action='store_true',
                        help='fail the second receipt selector write after the first selector is durable')
    parser.add_argument('--replace-member-path', action='store_true',
                        help='replace the admitted path until each ordinary writer exports')
    opts = parser.parse_args()
    if opts.replace_member_path and (opts.inflight or opts.failed_barrier or opts.failed_selector):
        parser.error('--replace-member-path requires clean writer export')
    opts.artifacts.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(dir='/dev/shm', prefix='tfg-') as name:
        run(opts, Path(name))


if __name__ == '__main__':
    main()
