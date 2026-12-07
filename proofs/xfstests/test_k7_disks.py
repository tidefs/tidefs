# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the K7 formatter's admission and command order; no devices or subprocesses."""
from contextlib import ExitStack
from pathlib import Path
import os
import stat
import subprocess
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

import k7_disks as disks

MIB = 1 << 20
SIZE = 32 * MIB
TEST, SCRATCH = '/dev/vdd', '/dev/vdb'
SERIALS = ('test-fixture', 'scratch-fixture')


def trial(root, args, *, action='format', fault=None, logical=4096):
    # Also expose an unrelated, equally large unmounted disk before the test disk.
    for node, serial, minor in [('vda', 'other', 0), ('vdb', SERIALS[1], 16), ('vdd', SERIALS[0], 48)]:
        disk = root/node
        (disk/'holders').mkdir(parents=True, exist_ok=True)
        (disk/'queue').mkdir(exist_ok=True)
        for file, value in [('serial', serial), ('dev', f'7:{minor}'), ('ro', 0),
                            ('size', SIZE//512), ('queue/logical_block_size', logical)]:
            (disk/file).write_text(str(value) + '\n')
    disk = root/'vdb'
    if fault == 'duplicate': (root/'vda/serial').write_text(SERIALS[1])
    if fault == 'missing': (disk/'serial').write_text('')
    if fault == 'partition': (disk/'vdb1').mkdir()
    if fault == 'holder': (disk/'holders/dm-0').touch()
    if fault == 'ro': (disk/'ro').write_text('1')
    if fault == 'wrong-capacity': (disk/'size').write_text(str(SIZE))
    if fault == 'unreadable': (disk/'size').unlink()
    if fault == 'wrong-node': (disk/'dev').write_text('7:17')
    log = []
    def command(*argv):
        op = argv[1] if argv[0] == 'dmsetup' else argv[0]
        if argv[0] == disks.sys.executable:
            op = 'vacant'
            assert Path(argv[1]).samefile(Path(__file__).with_name('k7_pool_mount.py'))
            assert argv[2] == 'vacant'
            assert argv[3:] in ((disks.TARGETS[0], TEST), (disks.TARGETS[1], SCRATCH))
        if op == 'tidefsctl':
            assert argv[1:4] == ('pool', 'create', '--no-mount')
        log.append((op, argv))
        if op == fault: raise subprocess.CalledProcessError(1, argv)
    def opened(device, flags):
        assert device in (TEST, SCRATCH) and flags == os.O_RDONLY | os.O_EXCL | os.O_NOFOLLOW
        if fault == 'busy': raise OSError('kernel claim')
        return 73
    def observed_size(argv):
        assert argv[:2] == ['blockdev', '--getsize64']
        if argv[-1].startswith('/dev/mapper/'):
            table = next(a[-1] for op, a in log if op == 'create')
            size = int(table.split()[1]) * 512
        else:
            assert argv[-1] in (TEST, SCRATCH)
            size = SIZE
        return str(size - int(fault == 'changed-size')).encode('ascii')
    def no_process(*args, **kwargs):
        raise AssertionError('attempted to execute a real command')
    with ExitStack() as stack:
        for obj, attr, replacement in [
                (disks, 'BLOCK', root), (disks, 'run', command),
                (os, 'open', opened), (os, 'fstat', lambda _: SimpleNamespace(
                    st_mode=stat.S_IFREG if fault == 'regular' else stat.S_IFBLK,
                    st_rdev=os.makedev(7, 48 if TEST in args else 16))), (os, 'close', lambda fd: None),
                (subprocess, 'check_output', observed_size),
                (subprocess, 'run', no_process)]:
            stack.enter_context(patch.object(obj, attr, replacement))
        try: disks.main('32', *SERIALS, action, *args)
        except (ValueError, OSError, subprocess.SubprocessError): return False, log
    return True, log


def simulate(args, **kw):
    with tempfile.TemporaryDirectory() as work:
        return trial(Path(work), args, **kw)


for args in [[], ['/dev/vda'], [SCRATCH+'1'], ['/dev/disk/by-id/other'], [SCRATCH, TEST],
             ['--unknown', SCRATCH], ['--size-bytes=', SCRATCH], ['--size-bytes=0', SCRATCH],
             ['--size-bytes=-1', SCRATCH], ['--size-bytes=4097', SCRATCH],
             [f'--size-bytes={SIZE+4096}', SCRATCH], ['--size-bytes='+'9'*24, SCRATCH]]:
    ok, log = simulate(args)
    assert not ok and not log, (args, log)
for fault in ('duplicate', 'missing', 'partition', 'holder', 'ro', 'wrong-capacity', 'unreadable',
              'wrong-node', 'vacant', 'busy', 'regular', 'changed-size'):
    ok, log = simulate([SCRATCH], fault=fault)
    assert not ok and all(op == 'vacant' for op, _ in log), (fault, log)
assert simulate(['test', SCRATCH], action='ready') == (False, [])
for role, dev in [('test', TEST), ('scratch', SCRATCH)]:
    ok, log = simulate([role, dev], action='ready')
    assert ok and [op for op, _ in log] == ['vacant']
    ok, log = simulate([dev]); assert ok
    assert [op for op, _ in log] == ['vacant', 'wipefs', 'dd', 'tidefsctl']
    assert log[1][1][-1] == dev and 'of='+dev in log[2][1] and dev in log[3][1]
    assert f'count={SIZE}' in log[2][1] and 'iflag=count_bytes' in log[2][1]
for logical in [512, 4096]:
    for limit in [4096, 12*MIB]:
        for args in [['--', f'--size-bytes={limit}', SCRATCH], ['--size-bytes', str(limit), SCRATCH]]:
            ok, log = simulate(args, logical=logical); assert ok
            assert [op for op, _ in log] == ['vacant', 'create', 'wipefs', 'dd', 'tidefsctl', 'blockdev', 'remove']
            create = log[1][1]; name = create[2]; mapped = '/dev/mapper/' + name
            assert create[-1] == f'0 {limit//512} linear {SCRATCH} 0'
            assert log[2][1][-1] == mapped and 'of='+mapped in log[3][1] and mapped in log[4][1]
            assert f'count={limit}' in log[3][1] and log[-1][1][-1] == name
sequence = ['vacant', 'create', 'wipefs', 'dd', 'tidefsctl', 'blockdev', 'remove']
ok, log = simulate(['--size-bytes=4096', SCRATCH], fault='changed-size')
assert not ok and [op for op, _ in log] == ['vacant', 'create', 'remove']
for fault in sequence[1:]:
    ok, log = simulate(['--size-bytes=4096', SCRATCH], fault=fault)
    wanted = sequence[:sequence.index(fault)+1] + ([] if fault in ('create', 'remove') else ['remove'])
    assert not ok and [op for op, _ in log] == wanted, (fault, log)
print('K7 disk controls: only uniquely labeled idle fixtures reached format; 512/4Kn size limits and owned-map cleanup checked')
