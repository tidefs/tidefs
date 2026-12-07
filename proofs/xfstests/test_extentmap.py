# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the v2023.05.14 generic/009 profile independently of the extractor."""
from itertools import groupby
import builtins
import difflib
import io
import os
import runpy
import stat
from pathlib import Path
import subprocess
import sys
import tempfile


# One symbol per 64-KiB region, not one symbol per physical extent.
FRESH = 'huuhh duudd uuuuu huudh huuuh duuhh duuuh uuuhh uuudh huuuh duuud uuuuu duuud ddduu uuddd uuddd'.split()
KEPT = ['huuhh'] + ['duudd'] * 8 + ['duuud'] * 4 + FRESH[13:]
LABEL = {'h': 'hole', 'u': 'mapped 0x800', 'd': 'mapped 0x0'}


MOUNT = 'mount\ttidefs\ts8\t/pool\n'


def frame(labels, scale):
    start = 0
    rows = []
    for i, (k, run) in enumerate(groupby(labels)):
        end = start + len(list(run)) * scale
        rows.append(f'{i}: [{start}..{end-1}]: {LABEL[k]}\n')
        start = end
    return 'map\n' + ''.join(rows) + MOUNT + f'end {start*512}\n'


def example(block):
    return 'fiemap32 %d\n' % block + ''.join(
        ''.join(frame(cells, 128) for cells in phase) + frame('d', block//512)
        for phase in (FRESH, FRESH, KEPT, KEPT)) + 'producers-ok\n'


def launch(capture, *args):
    # Substitute just the two Linux procfs records. Verify that the command
    # runs on the descriptor that the production collector actually checked.
    sys.path.insert(0, str(Path(capture).parent))
    _, _, _, target, _, *commands = args
    name = commands[-1]; real_open = builtins.open
    def proc_open(path, *a, **kw):
        if isinstance(path, str) and path.startswith('/proc/self/fdinfo/'):
            st = os.fstat(int(path.rsplit('/',1)[1]))
            directory = stat.S_ISDIR(st.st_mode)
            assert os.path.samestat(st, os.stat(target if directory else name))
            if not directory:
                os.environ.update(checked_file=name, checked_id=f'{st.st_dev}:{st.st_ino}')
            mode = os.environ['mode']; n = int(Path('map_index').read_text())
            wrong = ((mode == 'foreign-first' and directory and n == 0) or
                     (not directory and ((mode == 'foreign-last' and n == 67) or
                      (mode == 'foreign-ref' and name.endswith('.2')) or
                      (mode == 'foreign-16' and not name.endswith('.2') and n == 15) or
                      (mode in ('bad-then-foreign','bytes-then-foreign') and n == 2))))
            return io.StringIO('mnt_id: %d\n' % (43 if wrong else 42))
        if path == '/proc/self/mountinfo':
            return io.StringIO(f'42 11 0:27 / {target} rw - tidefs s8 rw\n43 11 0:28 / {target} rw - tidefs other rw\n')
        return real_open(path, *a, **kw)
    builtins.open = proc_open
    sys.argv = [capture, *args]
    runpy.run_path(capture, run_name='__main__')


def replay_commands(fd, args, is_ref, n, mode):
    """Apply the pinned command subset to real bytes and simulated sector labels."""
    def amount(word):
        return int(word[:-1])*1024 if word.endswith('k') else int(word)

    # common/punch removes the primary name for a fresh case. A retained
    # primary has nonzero EOF; its logical allocation survives the next call.
    prior = os.fstat(fd).st_size
    state = Path('sector-classes')
    sectors = state.read_text() if prior and not is_ref else ''
    if not is_ref: assert len(sectors)*512 == prior
    assert args[0] == '-f' and len(args[1:]) % 2 == 0
    for flag, command in zip(args[1::2], args[2::2]):
        assert flag == '-c'
        op, *words = command.split()
        if op == 'truncate':
            size, = map(amount, words)
            assert size % 512 == 0
            os.ftruncate(fd, size)
            sectors = sectors[:size//512].ljust(size//512, 'h')
        elif op in ('pwrite', 'fzero', 'falloc'):
            pos, length = map(amount, words); end = pos+length
            assert 0 < length and end <= os.fstat(fd).st_size
            if op != 'falloc':
                byte = 0xcd if op == 'pwrite' else 0
                assert os.pwrite(fd, bytes([byte])*length, pos) == length
            if pos % 512 or end % 512:
                # Case 17 zeroes the middle of an already written sector.
                assert op == 'fzero' and sectors[pos//512:(end+511)//512] == 'd'
                continue
            first, last = pos//512, end//512
            if op == 'falloc': replacement = sectors[first:last].replace('h','u')
            else: replacement = ('d' if op == 'pwrite' else 'u') * (last-first)
            sectors = sectors[:first] + replacement + sectors[last:]
        elif op == 'fiemap':
            assert words == ['-v'] and not is_ref
            print(' EXT: FILE-OFFSET BLOCK-RANGE TOTAL FLAGS')
            lo = 0
            for i, (k, run) in enumerate(groupby(sectors)):
                width = len(list(run)); hi = lo+width-1
                flags = '0x902' if mode=='wrong' and (n,i)==(2,0) else ('0x802' if k=='u' else '0x2')
                extent = f'hole {width}' if k == 'h' else f'{lo}..{hi} {width} {flags}'
                idx = i+1 if mode=='skipped-index' and (n,i)==(68,0) else i
                print(f' {idx}: [{lo}..{hi}]: {extent}'); lo = hi+1
        else:
            assert command in ('fsync','fadvise -d 0 0'), command  # no logical change
    if not is_ref: state.write_text(sectors)


def fixture_io(*args):
    assert args[:2] == ('-F','-i')
    args = args[2:]
    mode = os.environ['mode']
    if mode == 'plain':
        name = Path(args[-1]); fd = os.open(name, os.O_CREAT | os.O_RDWR, 0o666)
    else:
        name = Path(os.environ['checked_file']); held = os.fstat(0)
        assert args[-1]=='/proc/self/fd/0' and os.environ['checked_id']==f'{held.st_dev}:{held.st_ino}'
        fd = os.open(args[-1],os.O_RDWR) if sys.platform.startswith('linux') else os.dup(0)
        assert os.path.samestat(os.fstat(fd), held)
    ref = name.name.endswith('.2')
    with open('invocations','a') as log: print('reference' if ref else 'map',file=log)
    idx = Path('map_index'); n = int(idx.read_text()) + int(not ref)
    if not ref:
        assert args[-3:-1] == ('-c','fiemap -v')
        idx.write_text(str(n)+'\n')
    replay_commands(fd, args[:-1], ref, n, mode)
    if ref: return int(mode=='badref')
    if n==2 and mode=='bytes-then-foreign': os.pwrite(fd, b'!', 0)
    if n==68 and mode=='wrong-eof': os.ftruncate(fd,7)
    if n==68 and mode=='replace':
        size = os.fstat(fd).st_size
        name.rename('original'); name.touch(); os.truncate(name, size); os.ftruncate(fd,7)
    if mode == 'bad-then-foreign' and n == 2: return 77  # a tool exit, not an observer refusal
    return int((mode=='badlast' and n==68) or (mode=='badmap' and n==2))


def check_interruption(suite, root, env, run, *, fs_ok=True):
    # Use the packaged check's post-row decisions and unmodified golden output.
    source = (suite/'check').read_text()
    start = source.index('\t\tif [ -f $seqres.notrun ]; then')
    end = source.index('\n\tdone\n\n\tsect_stop=', start)
    code = source[start:end]
    test = root/'check-result'; actual = root/'check-out'
    (root/'check-out.out').write_bytes(run.stdout)
    for suffix in ('.notrun','.out.bad'):
        Path(str(test)+suffix).unlink(missing_ok=True)
    stubs = """
_test_unmount() { :; }; _scratch_unmount() { :; }; _adjust_oom_score() { :; }
_check_filesystems() { test "$fs_ok" = 1; }; _check_dmesg() { :; }; _check_kmemleak() { :; }
_dump_err_cont() { :; }; _dump_err() { :; }; _wallclock() { echo 1; }
_stash_test_status() { printf '%s' "$2" > check-status; }
"""
    if sys.platform == 'darwin':  # BSD sed requires an explicit in-place suffix.
        stubs += 'sed() { if [[ $1 == -i ]]; then shift; command sed -i "" "$@"; else command sed "$@"; fi; };\n'
    subprocess.run(['bash','-c',stubs+'judge() { for seqnum in generic/009; do\n'+code+'\ndone; }; judge'],
                   cwd=root, env=dict(env, seqres=str(test), tmp=str(actual), seq=str(suite/'tests/generic/009'),
                                      sts=str(run.returncode), tc_status='pass', timestamp='false',
                                      RESULT_DIR=str(root), diff='diff -u', DIFF_LENGTH='1', fs_ok=str(int(fs_ok)),
                                      TEST_FS_MODULE_RELOAD=''), check=True, stdout=subprocess.DEVNULL)
    verdict = (root/'check-status').read_text()
    assert Path(str(test)+'.notrun').exists() == (verdict == 'notrun')
    assert Path(str(test)+'.out.bad').exists() == (verdict == 'fail' and run.stdout != (suite/'tests/generic/009.out').read_bytes())
    return verdict


def capture_replay(executable, suite):
    """Run the packaged 009 and common/punch; replace xfs_io, not their pipelines."""
    executable, suite = Path(executable).resolve(), Path(suite).resolve()
    with tempfile.TemporaryDirectory() as work:
        root = Path(work).resolve(); common = root/'common'; common.mkdir()
        (common/'filter').touch()
        (common/'punch').write_text('. "$suite/common/punch"\n')
        (common/'preamble').write_text('''
_begin_fstest() { tmp="$PWD/tmp.$$"; echo "QA output created by 009"; }; _require_test() { :; }; _require_xfs_io_command() { :; }
_get_file_block_size() { echo 4096; }; _require_congruent_file_oplen() { :; }
_md5_checksum() { md5sum "$1" | cut -d ' ' -f1; }; _fail() { exit 1; }
tee() { command tee "$@" && [[ $mode != torn ]]; }
''')
        if sys.platform == 'darwin':
            with (common/'preamble').open('a') as f:
                # BSD od pads its fields and BSD head lacks GNU's negative count.
                f.write("od() { command od \"$@\" | awk '{$1=$1;print}'; }\n")
                f.write("head() { if [[ $* == '-n -1' ]]; then sed '$d'; else command head \"$@\"; fi; }\n")
        src = root/'src'; src.mkdir()
        (src/'tidefs-xfs-io').symlink_to(suite/'src/tidefs-xfs-io')
        for name, prefix in [('fixture-io',['--io']),('tidefs-capture-extentmap',['--launch',str(suite/'src/tidefs-capture-extentmap')])]:
            script = src/name
            script.write_text(f'#!{sys.executable}\nimport sys, runpy\nsys.argv[1:1]={prefix!r}\n'
                              f'runpy.run_path({str(Path(__file__).resolve())!r},run_name="__main__")\n')
            script.chmod(0o700)
        golden = (suite/'tests/generic/009.out').read_bytes()
        for mode in ('plain','good','wrong','wrong-eof','skipped-index','torn','badmap','badlast','badref','replace','foreign-last',
                     'foreign-first','foreign-ref','foreign-16','bad-then-foreign','bytes-then-foreign'):
            (root/'invocations').write_text(''); (root/'map_index').write_text('0\n')
            env = dict(os.environ, suite=str(suite), AWK_PROG='awk', LC_ALL='C', TEST_DIR=str(root), TEST_DEV='s8', mode=mode, here=str(root),
                       PYTHONDONTWRITEBYTECODE='1', XFS_IO_PROG=str(src/'fixture-io')+' -F -i',
                       FSTYP='tidefs', seqres=str(root/mode), TIDEFS_CAPTURE_EXTENTMAP=str(int(mode!='plain')))
            trace = root/(mode+'.extentmap')
            if mode.startswith('bad'):
                trace.write_text(example(4096))  # never reuse an old pass
            run = subprocess.run(['bash', suite/'tests/generic/009'], cwd=root, env=env,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            out = run.stdout
            wanted = (['map']*15+['reference','map','map'])*4
            stops = {'foreign-last':71, 'foreign-first':0, 'foreign-ref':15, 'foreign-16':16,
                     'replace':72, 'bad-then-foreign':2, 'bytes-then-foreign':2}
            assert (root/'invocations').read_text().splitlines() == wanted[:stops.get(mode,72)], mode
            expected_rc = 1 if mode == 'bad-then-foreign' else 77 if mode in stops else 0
            assert run.returncode == expected_rc, (mode, run.returncode, out[-500:])
            if mode == 'plain':
                assert not trace.exists() and b'0: [0..127]: data\n' in out
                assert out == golden, "\n".join(difflib.unified_diff(
                    golden.decode().splitlines(), out.decode().splitlines(), fromfile="009.out", tofile=mode))
            else:
                if mode in stops:
                    assert 'FIEMAP fixture unavailable:' in (root/(mode+'.full')).read_text(), mode
                    assert golden.startswith(out) == (mode != 'bytes-then-foreign'), mode
                    verdict = check_interruption(suite, root, env, run)
                    assert verdict == ('fail' if mode.endswith('then-foreign') else 'notrun'), mode
                    if mode == 'foreign-last':
                        assert check_interruption(suite, root, env, run, fs_ok=False) == 'fail'
                elif mode == 'wrong-eof':
                    assert out != golden and check_interruption(suite, root, env, run) == 'fail'
                else:
                    assert out == golden, mode
                if mode == 'replace': assert (root/'original').stat().st_size==7
                if mode in ('good','wrong','wrong-eof','skipped-index'):
                    r = subprocess.run([executable,trace,'tidefs','s8',str(root)],capture_output=True)
                    assert r.returncode == {'good':0,'wrong':1,'wrong-eof':1,'skipped-index':2}[mode], (mode,r.stderr)
                    if mode == 'wrong': assert b'pass 1 case 2:' in r.stderr
                    if mode == 'wrong-eof': assert b'pass 4 case 17: EOF 7, expected 4096' in r.stderr
                    if mode == 'skipped-index': assert b'pass 4 case 17:' in r.stderr
                else:
                    assert not trace.exists(), (mode, 'published evidence from a failed command')
                    assert not (root/(trace.name+'.part')).exists()
        print('Packaged generic/009: command-derived maps, checksums and hexdumps matched 009.out; only verified interrupted prefixes skipped')


def main(executable):
    with tempfile.TemporaryDirectory() as work:
        path = Path(work)/'009.extentmap'
        def expect(text, rc):
            path.write_text(text)
            result = subprocess.run([executable, path,'tidefs','s8','/pool'], capture_output=True)
            if result.returncode != rc:
                raise AssertionError((rc, result.returncode, result.stderr))
        for block in (512,4096,65536):
            expect(example(block), 0)
        good = example(4096)
        # Arbitrary same-type splits and allocation beyond EOF are irrelevant.
        single = frame('d', 8)
        split = 'map\n0: [0..2]: mapped 0x0\n1: [3..15]: mapped 0x0\n' + MOUNT + 'end 4096\n'
        expect(good.replace(single, split), 0)
        # A printed record after EOF still participates in the sequence.
        expect(good.replace(single, single.replace(MOUNT, '2: [8..15]: mapped 0x0\n'+MOUNT)), 2)
        first = frame(FRESH[0],128)
        for missing in (first.replace('1: [128..383]: mapped 0x800\n',''),
                        first.replace('1: [','0: ['), 'map\n'+MOUNT+'end 327680\n'):
            expect(good.replace(first, missing, 1), 2)
        expect(good.replace(first, 'map\n'+MOUNT+'end 0\n', 1), 1)  # independently observed wrong EOF
        # Bad framing at the end invalidates even an earlier extent mismatch.
        prefix, _, done = good.rpartition(single)
        expect(prefix.replace('0..127','0..126',1) + single.replace('0: [','1: [') + done, 2)
        # Other bits can be set anywhere, including in the same nibble as
        # FIEMAP_EXTENT_UNWRITTEN. No physical placement claim is involved.
        for flags in ('0x802','0x902','0xA01','0xC02','0xFFFFFFFE'):
            expect(good.replace('mapped 0x800', 'mapped '+flags),0)
            expect(good.replace('mapped 0x0','mapped '+flags,1),1)
        expect(good.replace('mapped 0x0','mapped 0xfffff7ff'),0)
        for before, after in [('0..127', '0..126'), ('0..127', '0..128'),
                              ('0..127', '1..127'), ('128..383','384..383'),
                              ('384..639','384..638'), (': mapped 0x800',': hole'),
                              ('end 327680','end 327681'), ('0..7','0..6')]:
            expect(good.replace(before,after,1),1)
        # Fresh and cumulative cases have different states; a reset is observable.
        expect(good.replace(frame('duudd',128)*8,frame('uuuuu',128)*8,1),1)
        legacy = good.replace('fiemap32 ', 'block ').replace('mapped 0x800','unwritten').replace('mapped 0x0','data')
        unstamped, marker, tail = good.rpartition('producers-ok\n')
        assert marker and not tail
        for bad in [good.replace(MOUNT,''), good.replace(MOUNT,MOUNT.replace('s8','foreign'),1),
                    legacy, unstamped, unstamped.replace('0..127','0..126',1),
                    good[:-1], good[:-4], good+frame('d',8), good.replace('fiemap32 4096','fiemap32 ?'),
                    good.replace('128..383','128-383',1), good.replace('0..127','0..126',1)[:-4]]:
            expect(bad,2)
        for token in ('0x','-1','0x100000000','0x80z','0x8_00','unwritten','hole'):
            expect(good.replace('mapped 0x800','mapped '+token,1),2)
    print('generic/009: 68 maps matched; combined unwritten flags decoded, gaps and wrong classes rejected; label-only traces inconclusive')

if __name__ == '__main__':
    if sys.argv[1] == '--launch': launch(*sys.argv[2:])
    elif sys.argv[1] == '--io': sys.exit(fixture_io(*sys.argv[2:]))
    elif len(sys.argv) == 3: capture_replay(sys.argv[1], sys.argv[2])
    else: main(sys.argv[1])
