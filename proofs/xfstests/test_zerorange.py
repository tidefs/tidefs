# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the full-image checker, including bytes beyond the upstream pread."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def cases():
    for b in (1024, 2048, 4096, 65536):
        for start, end in [(0, 1), (0, b-1), (0, b), (0, b+1), (b-1, 2*b-1),
                           (b-1, 2*b), (b-1, 2*b+1), (b, 2*b), (b//2, b+b//2)]:
            yield b, start, end


def record(b, start, end, data, rc=0):
    return f'call64 {b} {start} {end-start} {rc} ok regular {len(data)}\n'.encode() + data + b'\n'


def linux_fzero(fd, start, length):
    import ctypes
    fallocate = ctypes.CDLL(None, use_errno=True).fallocate64
    fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64]
    if fallocate(fd, 16, start, length) != 0:
        raise OSError(ctypes.get_errno(), 'fallocate64(FALLOC_FL_ZERO_RANGE)')


def capture_replay(checker, suite):
    """Run packaged 008 and common/punch, substituting only Linux observations and xfs_io."""
    checker, suite = Path(checker).resolve(), Path(suite).resolve()
    with tempfile.TemporaryDirectory() as work:
        w = Path(work).resolve(); common = w/'common'; common.mkdir(); src = w/'src'; src.mkdir()
        (common/'punch').symlink_to(suite/'common/punch')
        (common/'preamble').write_text('_begin_fstest() { :; }; _require_test() { :; }; _require_xfs_io_command() { :; }; _fail() { exit 1; }\n')
        (common/'filter').write_text('_filter_xfs_io_unique() { cat; }\n')
        (src/'tidefs-xfs-io').symlink_to(suite/'src/tidefs-xfs-io')
        (src/'tidefs-check-zerorange').symlink_to(checker)
        image_dir = w/'test'; image_dir.mkdir(); trace = w/'008.zerorange'
        def fixture(name, body):
            file = src/name; file.write_text('#!' + sys.executable + '\n' + body); file.chmod(0o700)
        fixture('mount_witness.py', '''import builtins, io, os, runpy, sys
from pathlib import Path
# Use the packaged mount reader on the *actual* inherited stdin descriptor.
image, = Path(os.environ['TEST_DIR']).glob('008.*')
assert os.path.samestat(os.fstat(0), image.stat())
real_open = builtins.open
n = int(Path('count').read_text()) + 1; Path('count').write_text(str(n))
source = 'other' if str(n) == os.environ['wrong_site'] else 's8'
def proc_open(path, *args, **kwargs):
    if path == '/proc/self/fdinfo/0': return io.StringIO('mnt_id: 42\\n')
    if path == '/proc/self/mountinfo': return io.StringIO(f'42 11 0:27 / {image.parent} rw - fuse {source} rw\\n')
    return real_open(path, *args, **kwargs)
builtins.open = proc_open
runpy.run_path(os.environ['reader'], run_name='__main__')
''')
        fixture('tidefs-strace', '''import os, sys
from pathlib import Path
args = sys.argv[sys.argv.index('--')+1:]
os.environ['trace_note'] = sys.argv[sys.argv.index('-o')+1]
os.execv(args[0], args)
''')
        fixture('fixture-io', '''import os, sys
from pathlib import Path
assert sys.argv[1:3] == ['-F', '-i']
args = sys.argv[3:]
if args == ['-V']: sys.exit(0)
image, = Path(os.environ['TEST_DIR']).glob('008.*')
assert args[-1] == '/proc/self/fd/8' and os.path.samestat(os.fstat(8), image.stat())
commands = [args[i+1].split() for i,k in enumerate(args) if k == '-c']
with os.fdopen(8, 'r+b') as f:
    f.truncate(0)
    for op,*fields in commands:
        if op == 'pwrite':
            flag,pattern,off,length = fields; assert flag == '-S'; f.seek(int(off)); f.write(bytes([int(pattern,0)])*int(length))
        elif op == 'fzero':
            off,length = map(int,fields); f.seek(off); f.write(bytes(length))
            Path(os.environ['trace_note']).write_text(f'fallocate(3<{image}>, FALLOC_FL_ZERO_RANGE, {off}, {length}) = 0\\n')
        else: assert op == 'pread'
''')
        env = dict(os.environ, here=str(w), FSTYP='fuse', TEST_DEV='s8', TEST_DIR=str(image_dir),
                   seqres=str(w/'008'), XFS_IO_PROG=str(src/'fixture-io')+' -F -i', TIDEFS_CAPTURE_ZERORANGE='1',
                   reader=str(checker.parent/'mount_witness.py'), PYTHONDONTWRITEBYTECODE='1')
        for fault in ('0','36'):
            (w/'count').write_text('0')
            # The pinned row names its testfile after its PID; start each run clean.
            for previous in image_dir.iterdir(): previous.unlink()
            subprocess.run(['bash', suite/'tests/generic/008'], cwd=w, env=dict(env,wrong_site=fault),
                           check=True, stdout=subprocess.DEVNULL, timeout=60)
            assert (w/'count').read_text() == '36'
            assert trace.exists() == (fault == '0') and not (w/'008.zerorange.part').exists()
            if trace.exists(): subprocess.run([checker,trace,'fuse','s8',image_dir], check=True)
    print('Packaged generic/008: the held fd reached the mount reader in all 36 cases; a wrong final mount discarded the witness')


def main(exe, linux_dir=None):
    if linux_dir is not None and not sys.platform.startswith('linux'):
        raise SystemExit('actual FALLOC_FL_ZERO_RANGE requires Linux')
    with tempfile.TemporaryDirectory(dir=linux_dir) as files, tempfile.TemporaryDirectory() as work:
        image, trace, calls = Path(files).resolve()/'image', Path(work)/'008.zerorange', Path(work)/'calls'
        def syscall(path,o,n):
            return f'fallocate(3<{path}>, FALLOC_FL_ZERO_RANGE, {o}, {n}) = 0\n'
        good, variants = [], []
        for b, start, end in cases():
            with image.open('w+b') as f:
                f.write(b'A'*b + b'B'*b)
                f.flush()
                if linux_dir is None:  # byte-writing control, not a Linux fzero test
                    f.seek(start)
                    f.write(bytes(end-start))
                    calls.write_text(syscall(image,start,end-start))  # synthetic parser input
                else:
                    subprocess.run(['strace','-qq','-y','-e','trace=fallocate','-e','signal=none',
                        '-o',calls,'--',sys.executable,__file__,'--linux-fzero',
                        str(f.fileno()),str(start),str(end-start)],pass_fds=(f.fileno(),),
                        env=dict(os.environ,LC_ALL='C'),check=True)
                f.flush()
                data = image.read_bytes()
                captured = subprocess.check_output([exe,'--capture-held',str(b),f'fzero {start} {end-start}','0',image,calls], stdin=f)
            assert captured == record(b, start, end, data)
            if end > 2*b:
                # Identical bytes throughout xfstests' pread(0, 2*b).
                variants += [(len(good), record(b,start,end,fault)) for fault in
                             (data[:-1], data[:-1]+b'!', data+b'\x00')]
            good.append(captured)
        # These are mount-table fixtures, not a mounted TideFS result. The
        # guest reader gets its expected mount independently of the trace.
        carrier = ('fuse', 'test008', '/mnt/test')
        def receipt(args): return ('mount\t' + '\t'.join(args) + '\n').encode()
        def check(data, rc, args=carrier):
            trace.write_bytes(data)
            r = subprocess.run([exe, trace, *args],capture_output=True)
            if r.returncode != rc:
                raise AssertionError((rc,r.returncode,r.stderr))
        def expect(frames, rc):
            check(b''.join(receipt(carrier) + frame for frame in frames), rc)
        expect(good,0)
        check(b''.join(good), 2)
        kernel = ('tidefs', '/dev/vdb', '/mnt/tidefs')
        check(b''.join(receipt(kernel) + frame for frame in good), 0, kernel)
        for wrong in [('fuse','scratch',carrier[2]), ('tidefs',*carrier[1:]), (*carrier[:2],'/mnt/other')]:
            # Even a late provenance error invalidates an earlier mismatch.
            frames = [receipt(carrier) + f for f in good]
            frames[-1] = receipt(wrong) + good[-1]
            check(b''.join(frames), 2)
            frames[0] = frames[0].replace(b' 0 ok regular', b' 1 ok regular', 1)
            check(b''.join(frames), 2)
        # A name with the right bytes is not necessarily the file operated on.
        link = Path(files)/'link'
        link.symlink_to(image.name)
        b,start,end = list(cases())[-1]
        args = [exe,'--capture-held',str(b),f'fzero {start} {end-start}','0']
        with image.open('r+b') as held:
            line = syscall(image,start,end-start)
            for invalid_call in ('',line[:-1],line+line,line.replace(str(image),'other'),
                                 line.replace('ZERO_RANGE','KEEP_SIZE'),syscall(image,start+1,end-start),
                                 syscall(image,start,end-start-1),line.replace('= 0','= ?')):
                calls.write_text(invalid_call)
                result = subprocess.run(args + [image,calls],stdin=held,capture_output=True)
                assert result.returncode == 2 and not result.stdout, invalid_call
            calls.write_text(line.replace('= 0','= -1 EOPNOTSUPP (Operation not supported)'))
            refused = subprocess.check_output(args + [image,calls],stdin=held)
            expect(good[:-1]+[refused],1)
            expect(good[:-1]+[refused[:-1]],2)
            for path,state in [(Path(files)/'absent','missing'), (link,'nonregular'), (Path(files),'nonregular')]:
                calls.write_text(syscall(path,start,end-start))
                frame = subprocess.check_output(args + [path,calls], stdin=held)
                assert frame == f'call64 {b} {start} {end-start} 0 ok {state}\n\n'.encode()
                expect(good[:-1]+[frame],1)
                expect(good[:-1]+[frame[:-1]],2)
            replacement = Path(files)/'replacement'
            replacement.write_bytes(image.read_bytes())
            replacement.replace(image)
            held.write(b'!'); held.flush()
            for path in (image, image/'child'):
                calls.write_text(syscall(path,start,end-start))
                invalid = subprocess.run(args + [path,calls], stdin=held, capture_output=True)
                assert invalid.returncode == 2 and not invalid.stdout, path
        calls.write_text(line)
        invalid = subprocess.run(args + [image,calls], input=b'not a file', capture_output=True)
        assert invalid.returncode == 2 and not invalid.stdout
        for i,bad in variants:
            expect(good[:i]+[bad]+good[i+1:],1)
        for i in (0,3,7):
            hdr, body = good[i].split(b'\n',1)
            # Wrong zeroed byte, wrong preserved byte or nonzero operation status.
            if i==7:
                hdr=hdr.replace(b' 0 ok regular 2048', b' 5 ok regular 2048')
            else:
                body=body.replace(b'\0' if i==0 else b'B',b'!',1)
            expect(good[:i]+[hdr+b'\n'+body]+good[i+1:],1)
        for bad in (good[:-1], good[1:]+good[:1], good+good[-1:], good[:-1]+[good[-1][:-1]]):
            expect(bad,2)
        for old in (b'zero ', b'held ', b'fd64 '):
            legacy = [frame.replace(b'call64 ', old, 1).replace(b' ok regular ', b' regular ', 1) for frame in good]
            expect(legacy, 2)
            expect(good[:-1] + legacy[-1:], 2)
        i, bad = variants[0]
        expect(good[:i]+[bad]+good[i+1:-1],2)
    print(f'generic/008: 36 held-file snapshots accepted ({"traced Linux fzero" if linux_dir else "byte writes and synthetic syscall records"}); missing calls inconclusive; refused calls, wrong EOF and wrong bytes rejected')

if __name__ == '__main__':
    if sys.argv[1:2] == ['--linux-fzero']:
        linux_fzero(*map(int, sys.argv[2:]))
    elif sys.argv[1:2] == ['--replay']:
        capture_replay(*sys.argv[2:])
    else:
        main(*sys.argv[1:])
