# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the K7 guard and guest decisions without mounting or unmounting anything."""
import io
import os
import stat
from pathlib import Path
import re
import sys
import tempfile
import textwrap
import time
from types import SimpleNamespace
from unittest.mock import patch

import k7_pool_mount as guard

target = '/mnt/tidefs'
device = '/dev/vdb'
root = '24 1 0:7 / / rw - tmpfs rootfs rw\n'
pool = f'41 24 253:16 / {target} rw shared:1 - tidefs {device} rw\n'


def inspect(table, visible='41', number='253:16'):
    return guard.inspect(table, target, device, '253:16', visible, number)


assert inspect(root + pool) is True
assert inspect(root, '24', '0:7') is False
for table, visible, number in [
    (root + pool.replace('tidefs /dev/vdb', 'tmpfs tmpfs'), '41', '253:16'),
    (root + pool.replace('/dev/vdb', '/dev/vdc'), '41', '253:16'),
    (root + pool.replace('253:16', '253:32'), '41', '253:32'),
    (root + pool.replace(' / /mnt', ' /sub /mnt'), '41', '253:16'),
    (root + pool + pool.replace('41 24', '42 41'), '42', '253:16'),
    (root + pool + f'43 41 0:8 / {target}/sub rw - tmpfs tmpfs rw\n', '41', '253:16'),
    (root + pool + pool.replace('41 24', '42 24').replace(target, '/alias'), '41', '253:16'),
    (root + pool.replace(target, '/alias'), '24', '0:7'),
    (root + pool, '24', '0:7'), (root + pool, '41', '0:7'),
    (root + 'unreadable\n', '24', '0:7'), (root.rstrip(), '24', '0:7'), ('', '24', '0:7'),
]:
    try:
        inspect(table, visible, number)
    except ValueError:
        pass
    else:
        raise AssertionError((table, visible, number))

# Real directory-descriptor operations on disposable data only; simulated
# mount IDs distinguish a mounted child even when st_dev stays the same.
with tempfile.TemporaryDirectory() as work:
    base = Path(work); owned = base/'pool'; foreign = base/'foreign'
    owned.mkdir(); foreign.mkdir(); (foreign/'keep').write_text('external')
    nested = owned/'nested'; nested.mkdir(); (nested/'keep').write_text('child')
    child_ino = nested.stat().st_ino
    fd = os.open(owned, guard.DIR)
    try:
        with patch.object(guard, 'mount_id', lambda d: '42' if os.fstat(d).st_ino == child_ino else '41'):
            try:
                guard.empty_tree(fd, '41')
            except ValueError:
                pass
            else:
                raise AssertionError('entered foreign mount')
        assert (nested/'keep').read_text() == 'child'
        (owned/'link').symlink_to(foreign, target_is_directory=True)
        # If the pathname is replaced, cleanup still uses the original fd.
        owned.rename(base/'original'); owned.mkdir(); (owned/'keep').touch()
        with patch.object(guard, 'mount_id', lambda d: '41'):
            guard.empty_tree(fd, '41')
        assert list((base/'original').iterdir()) == [] and (owned/'keep').is_file()
        assert (foreign/'keep').read_text() == 'external'
    finally:
        os.close(fd)

# Launch a real child against the descriptor. Only the guest target, device
# stat and mountinfo/fdinfo observations are supplied by the control.
with tempfile.TemporaryDirectory() as work:
    base = Path(work)
    child = base/'row'
    child.write_text(f'''#!{sys.executable}
import os, sys
assert len(sys.argv) == 3 and sys.argv[2] == {device!r}
fd = os.open('row-ran', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=int(sys.argv[1]))
os.write(fd, b'held'); os.close(fd)
sys.exit(int(os.environ['probe_rc']))
''')
    child.chmod(0o700)
    for scenario, rc, expected in [('stable',0,0), ('stable',1,4), ('stable',2,2), ('stable',4,2),
                                   ('rename',0,2), ('rename',1,2), ('remount',0,2), ('remount',1,2),
                                   ('foreign-before',0,2), ('nested-after',0,2)]:
        case = base/f'{scenario}-{rc}'; case.mkdir(); named = case/'named'; named.mkdir()
        original = case/'original'; devno = named.stat().st_dev
        fake_dev = SimpleNamespace(st_mode=stat.S_IFBLK, st_rdev=devno)
        n = f'{os.major(devno)}:{os.minor(devno)}'
        table = (root+pool).replace('253:16', n)
        opens = []
        native_open = os.open
        def open_target(path, flags):
            assert path == target
            fd = native_open(named, flags); opens.append(fd); return fd
        def mountinfo(path):
            assert path == '/proc/self/mountinfo'
            if scenario == 'foreign-before': return io.StringIO(table.replace(device, '/dev/vdc'))
            if len(opens) == 1 and scenario == 'rename':
                # Swap just after the fd was opened; both paths are on one device.
                named.rename(original); named.mkdir()
            if len(opens) == 2 and scenario == 'nested-after':
                return io.StringIO(table + f'43 41 0:8 / {target}/sub rw - tmpfs tmpfs rw\n')
            return io.StringIO(table.replace('41 24', '42 24') if mid() == '42' else table)
        def mid(): return '42' if scenario == 'remount' and len(opens) == 2 else '41'
        with patch.object(guard.os,'stat',return_value=fake_dev), patch.object(guard.os,'open',open_target), \
             patch.object(guard,'open',mountinfo,create=True), patch.object(guard,'mount_id',lambda fd: mid()), \
             patch.dict(os.environ, probe_rc=str(rc)):
            try: result = guard.main('run', target, device, str(child))
            except (OSError,ValueError): result = 2  # same refusal as the CLI
        assert result == expected, (scenario,rc,result)
        assert (named/'row-ran').exists() == (scenario not in ('rename','foreign-before'))
        if scenario == 'rename': assert (original/'row-ran').read_bytes() == b'held'
print('K7 range probes: child uses the held pool; changed inode, mount ID or mount table withholds the verdict')


# Execute the helpers taken from the guest. The command stub refuses every
# action outside the expected sequence, including an unexpected unmount.
guest = (Path(__file__).resolve().parents[2]/'nix/vm/k7-vfs-xfstests-nixos-test.nix').read_text()
helpers = textwrap.dedent(guest[guest.index('        def guard(action,'):guest.index('        if not ensure_test_mount("mount_kernel_vfs"')])
scratch = '/mnt/tidefs-scratch'


def decision(fn, expected, steps):
    pending = list(steps)
    def run(argv, timeout):
        kind, path, result = pending.pop(0)
        if kind in ('mount', 'umount'):
            assert argv == (['umount', scratch] if kind == 'umount' else ['mount', '-i', '-v', '-t', 'tidefs', device, target])
        else:
            assert argv == [sys.executable, '${flake.outPath}/proofs/xfstests/k7_pool_mount.py', kind, path, device if path == target else '/dev/vdc']
        return result, 'control'
    env = dict(run=run, sys=sys, pool_dev=device, scratch_dev='/dev/vdc', step_timeout=60,
               mount_probe_timeout=10, record=lambda *a, **k: None, classify_failure=lambda *a: 'MountFailure')
    exec(helpers, env)
    got = env['prepare_pool']()[0] if fn == 'clean' else env['ensure_test_mount']('before', initial=(fn=='initial'))
    assert got == expected and not pending, (fn, got, pending)


for rc in (2, 124):
    decision('before', False, [('probe',target,rc)])
decision('initial', False, [('chmod',target,2)])
decision('before', True, [('probe',target,0)])
decision('before', True, [('probe',target,3), ('mount',target,0), ('chmod',target,0)])
decision('before', False, [('probe',target,3), ('mount',target,0), ('chmod',target,2)])
decision('clean', False, [('probe',scratch,2)])
decision('clean', False, [('probe',scratch,0), ('umount',scratch,1)])
decision('clean', False, [('probe',scratch,0), ('umount',scratch,0), ('probe',scratch,0)])
decision('clean', True, [('probe',scratch,0), ('umount',scratch,0), ('probe',scratch,3), ('empty',target,0), ('probe',target,0)])
decision('clean', False, [('probe',scratch,3), ('empty',target,124)])
decision('clean', False, [('probe',scratch,3), ('empty',target,0), ('probe',target,3)])

# Exercise admission of two upstream rows. Refusal must break the queue
# before launching the checker, not just return a diagnostic from a helper.
start = guest.index('        range_probes = ')
entry = textwrap.dedent(guest[start:guest.index('            case_dir = ', start)])
# Substitute only the Nix-built executable; exercise the real guest dispatch.
entry = re.sub(r'\$\{rangeProbe "([a-z-]+)" "[a-z_]+\.c"\}', r'/probe/\1', entry)
entry += '    launched.append(test_name)\n'
rows = ['generic/001', 'generic/002']
for have_mount, cleaned, wanted in [(False, False, ['deferred', 'deferred']),
                                    (True, False, ['harness-fail', 'deferred']),
                                    (True, True, [])]:
    verdicts, launched, prepared = {}, [], []
    def record(name, status, *args, **kwargs):
        verdicts[name] = status
    def remaining(status, *args, **kwargs):
        for row in rows:
            verdicts.setdefault(row, status)
    def prepare():
        prepared.append(True)
        return cleaned, 'control'
    exec(entry, dict(re=re, requested_tests=rows, ensure_test_mount=lambda name: have_mount,
                     prepare_pool=prepare, record=record, record_remaining=remaining, launched=launched))
    assert list(verdicts.values()) == wanted and launched == (rows if cleaned else [])
    assert len(prepared) == (2 if cleaned else int(have_mount))
print('K7 guest: only the selected pool permits row cleanup; foreign mount, stale unmount, or failed cleanup stops preparation')

for name in ('collapse-blocks', 'direct-read-prefix', 'direct-write-position', 'fiemap-alignment', 'fiemap-last', 'keep-size', 'punch-zero',
             'reserve-holes', 'sparse-seek', 'truncate-regrow', 'write-overlap'):
    for rc, expected in [(0, 'pass'), (4, 'product-fail'), (1, 'harness-fail'), (2, 'harness-fail'), (124, 'harness-fail')]:
        calls, outcomes = [], []
        def run(argv, timeout):
            calls.append(argv)
            assert timeout == 17
            return rc, 'probe output'
        env = dict(re=re, sys=sys, time=time, requested_tests=['tidefs/' + name], pool_dev=device,
                   per_test_timeout=17, run=run, set_active_xfstest=lambda *_: None,
                   clear_active_xfstest=lambda _: None,
                   record=lambda row, verdict, output, **kw: outcomes.append((row, verdict, output)))
        exec(helpers, env)
        env['ensure_test_mount'] = lambda _: True  # admission is exercised above
        exec(entry, env)
        assert calls == [[sys.executable, '${flake.outPath}/proofs/xfstests/k7_pool_mount.py',
                          'run', target, device, '/probe/' + name]]
        assert outcomes == [('tidefs/' + name, expected, 'probe output')]
