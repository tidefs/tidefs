# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Use ordinary bytes, not a Linux fallocate claim, to exercise the collector."""
from pathlib import Path
import builtins
import hashlib
import io
import os
import runpy
import subprocess
import sys
import tempfile

U = 65536


def launch(capture, *args):
    # Use the actual capture and mount reader. Substitute only Linux procfs
    # records, and save the identity observed on that descriptor for byte_io.
    sys.path.insert(0, str(Path(capture).parent))
    target = Path(args[-1]); key = Path(os.environ['identity']); real_open = builtins.open
    if os.environ['packaged'] == '1':
        published = Path(os.environ['seqres'] + '.collapse')
        assert not published.exists() and published.with_suffix('.collapse.part').exists()
    def proc_open(path, *a, **kw):
        if isinstance(path, str) and path.startswith('/proc/self/fdinfo/'):
            st = os.fstat(int(path.rsplit('/',1)[1]))
            name, = target.iterdir(); assert os.path.samestat(st, name.stat())
            key.write_text(f'{st.st_dev} {st.st_ino}')
            return io.StringIO('mnt_id: 42\n')
        if path == '/proc/self/mountinfo':
            source = 'other' if os.environ['mode']=='wrong-mount' else 's8'
            return io.StringIO(f'42 11 0:27 / {target} rw - fuse {source} rw\n')
        return real_open(path, *a, **kw)
    builtins.open = proc_open
    sys.argv = [capture, *args]
    runpy.run_path(capture, run_name='__main__')


def byte_io(command, path):
    op, *args = command.split()
    assert path == '/proc/self/fd/0'
    st = os.fstat(0); assert Path(os.environ['identity']).read_text() == f'{st.st_dev} {st.st_ino}'
    # macOS has no Linux procfs. Both branches operate on the inherited inode.
    with open(path if sys.platform.startswith('linux') else os.dup(0), 'r+b') as f:
        f.seek(0)
        if op == 'fcollapse' and int(args[0]) == 0 and os.environ['mode']=='replace':
            name, = Path(os.environ['TEST_DIR']).iterdir()
            name.rename(name.with_suffix('.original')); name.write_bytes(b'replacement')
        if op == 'truncate':
            f.truncate(int(args[0]))
        elif op == 'pwrite':
            assert args[0] == '-S'
            tag, pos, size = (int(s, 0) for s in args[1:])
            f.seek(pos)
            f.write(bytes([tag]) * size)
        elif op == 'fpunch':
            pos, size = map(int,args)
            f.seek(pos)
            f.write(bytes(size))
        elif op == 'fcollapse':
            pos, size = map(int,args)
            image = f.read()
            if pos == 0 and os.environ['mode'] == 'tail':
                result = image[:-size]  # remove the other end, same EOF
            else:
                result = image[:pos] + image[pos+size:]
            f.seek(0)
            f.write(result)
            f.truncate()
        elif op == 'falloc':
            pos, size = map(int,args)
            assert pos+size <= os.fstat(f.fileno()).st_size  # no visible byte change
        else:
            assert op == 'fsync'
            os.fsync(f.fileno())


def trace_io(*args):
    assert args[:5] == ('-qq','-y','-e','trace=fallocate','-o')
    note, tool, flag, command, path = args[5:]
    assert flag == '-c' and path == '/proc/self/fd/0'
    name, = Path(os.environ['TEST_DIR']).iterdir()
    assert os.path.samestat(name.stat(), os.fstat(0))
    op, off, length = command.split()
    modes = {'falloc':'0', 'fcollapse':'FALLOC_FL_COLLAPSE_RANGE',
             'fpunch':'FALLOC_FL_KEEP_SIZE|FALLOC_FL_PUNCH_HOLE'}
    flags = modes[op]; result = '0'; mode = os.environ['mode']
    if op == 'falloc' and mode == 'refused-reserve': result = '-1 ENOSPC (No space left on device)'
    if mode == 'foreign-call': name = name.with_suffix('.other')
    if mode == 'wrong-operation': flags = 'FALLOC_FL_ZERO_RANGE'
    # The first two collapse calls have the same arguments. Simulate a tracer
    # that exits zero but does not touch its log on the second invocation.
    marker = Path(os.environ['identity']).with_suffix('.called')
    if mode != 'missing-call' or not marker.exists():
        Path(note).write_text(f'fallocate(3<{name}>, {flags}, {off}, {length}) = {result}\n')
    marker.touch()
    os.execv(tool, [tool, flag, command, path])


def main(executable, suite=None):
    executable = Path(executable).resolve()
    capture_script = (Path(suite)/'src/tidefs-capture-collapse' if suite else
                      Path(__file__).with_name('capture_collapse.py')).resolve()
    with tempfile.TemporaryDirectory() as work:
        root = Path(work).resolve(); src = root/'src'; src.mkdir()
        def shim(name, *args):
            path = src/name
            path.write_text(f'#!{sys.executable}\nimport runpy, sys\nsys.argv[1:1] = {list(args)!r}\n'
                            f'runpy.run_path({str(Path(__file__).resolve())!r}, run_name="__main__")\n')
            path.chmod(0o700)
            return path
        adapter = shim('byte-io')
        shim('tidefs-strace', '--trace')
        wrapper = shim('tidefs-capture-collapse', '--launch', str(capture_script))
        (src/'tidefs-check-collapse').symlink_to(executable)
        fixture = root/'fixture'; fixture.mkdir(); trace = root/'012.collapse'
        expected = ['fuse','s8',str(fixture)]
        if suite:
            (src/'tidefs-xfs-io').symlink_to(Path(suite).resolve()/'src/tidefs-xfs-io')
            common = root/'common'; common.mkdir()
            (common/'preamble').write_text('_begin_fstest() { :; }; _supported_fs() { :; }; _require_test() { :; }; _require_xfs_io_command() { :; }; _check_test_fs() { :; }\n')
            (common/'filter').touch(); (common/'punch').write_text('_test_generic_punch() { :; }\n')
        def capture(mode):
            key = root/'identity'; key.unlink(missing_ok=True)
            key.with_suffix('.called').unlink(missing_ok=True)
            env = dict(os.environ, mode=mode, identity=str(key), PYTHONDONTWRITEBYTECODE='1',
                       here=str(root), XFS_IO_PROG=str(adapter)+' -F -i', FSTYP='fuse', TEST_DEV='s8', TEST_DIR=str(fixture),
                       seqres=str(root/'012'), TIDEFS_CAPTURE_COLLAPSE='1', packaged=str(int(suite is not None)))
            want = mode not in ('wrong-mount','replace','missing-call','wrong-operation','foreign-call')
            if suite:
                subprocess.run(['bash',Path(suite).resolve()/'tests/generic/012'], cwd=root, env=env, check=True, timeout=90)
                assert trace.exists() == want and not (root/'012.collapse.part').exists()
            else:
                with trace.open('wb') as f:
                    r = subprocess.run([wrapper,src/'tidefs-check-collapse',adapter,*expected], stdout=f, env=env, timeout=90)
                assert (r.returncode == 0) == want
            assert key.exists()
            if mode == 'replace':
                original, = fixture.glob('*.original')
                assert original.read_bytes() == b'D'*U + b'E'*U + b'F'*U
                assert original.with_suffix('').read_bytes() == b'replacement'
            else: assert not list(fixture.iterdir())
            return trace.read_bytes() if want else None
        def expect(text, rc):
            trace.write_bytes(text)
            r = subprocess.run([executable,trace,*expected],capture_output=True)
            if r.returncode != rc: raise AssertionError((rc,r.returncode,r.stderr))
        good = capture('good'); expect(good,0)
        faulty = capture('tail'); expect(faulty,1)
        refused = capture('refused-reserve'); expect(refused,1)
        assert b'ENOSPC,ok' in refused  # reserve then punch in the same setup phase
        assert refused.replace(b'ENOSPC', b'ok') == good  # identical bytes, EOF and tool status
        for mode in ('missing-call','wrong-operation','foreign-call','wrong-mount','replace'):
            capture(mode)
        receipt, images = good.split(b'\n',1)
        assert receipt == ('mount\t'+'\t'.join(expected)).encode()
        expect(images,2); expect(receipt.replace(b'\ts8\t',b'\tother\t')+b'\n'+images,2)
        # Locate both full last images, not merely a differing trace byte.
        prefix = f'13 after 0 ok {3*U}\n'.encode()
        assert good.split(prefix)[1] == b'D'*U + b'E'*U + b'F'*U + b'\ndone\n'
        assert faulty.split(prefix)[1] == b'B'*U + b'C'*U + b'D'*U + b'\ndone\n'
        uniform = bytes([0xcd]) * (5*U)
        assert uniform[2*U:] == uniform[:-2*U]
        assert hashlib.md5(uniform[2*U:]).hexdigest() == 'cc767c0ddc3ff5704c2de7f801707d85'
        head,tail = good.rsplit(prefix,1)
        expect(head + prefix + b'!' + tail[1:],1)
        expect(head + prefix.replace(b'196608',b'196607') + tail[1:],1)
        expect(good.replace(b'0 before 0 ',b'0 before 5 ',1),1)
        for malformed in (good.replace(b'13 after 0 ok ', b'13 after 0 ', 1),
                          refused[:-5], good[:-5], good+b'!', good.replace(b'13 after ',b'12 after '),
                          faulty[:-5], good.replace(b'0 before ',b'0 after ',1)):
            expect(malformed,2)
    print('generic/012: 14 tagged image pairs; refused reservation rejected despite matching bytes; missing or misattributed calls inconclusive')

if __name__ == '__main__':
    if os.environ.get('packaged') == '1' and sys.argv[1] not in ('--trace','--launch'):
        assert sys.argv[1:3] == ['-F','-i']
        del sys.argv[1:3]
    if sys.argv[1] == '-c':
        byte_io(sys.argv[2],sys.argv[3])
    elif sys.argv[1] == '--trace':
        trace_io(*sys.argv[2:])
    elif sys.argv[1] == '--launch':
        launch(*sys.argv[2:])
    else:
        main(*sys.argv[1:])
