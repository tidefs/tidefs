# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One row-sized control, plus each of its 39 wrong-field transitions."""
import os
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
sys.dont_write_bytecode = True

f1, d, f2, f3 = 'dir1/file1', 'dir2', 'dir2/file2', 'dir2/file3'
# Each value denotes a distinct nanosecond *in the same second*.
# Previous-sample indices are one-based as in the actual row's comparisons.
samples = [
    (f1, 0, (1,1,1)), (f1, 1, (2,1,1)), (f1, 2, (2,1,1)), (f1, 3, (2,1,1)),
    (d, 0, (3,3,3)), (d, 5, (3,4,4)), (f2, 0, (4,4,4)), (f2, 7, (5,4,4)),
    (d, 6, (3,4,4)), (f3, 0, (6,6,6)), (f3, 10, (6,6,6)),
    (f1, 0, (2,1,1)), (f1, 12, (2,8,8)), ('dir1/file1_renamed', 13, (2,8,9)),
    (f3, 11, (10,6,6)), (f3, 15, (11,6,6)),
    (d, 0, (3,6,6)), (f3, 0, (11,6,6)), (d, 17, (3,6,6)), (f3, 18, (11,6,6)),
]

phases = ['rel-rw'] * 3 + ['nodi-rw'] * 6 + ['no-rw'] * 5 + ['strict-rw'] * 4 + ['strict-ro'] * 2

def encode(i, p, _, fields):
    return f'fuse\ts8\t{phases[i]}\t{p}\t' + ';'.join(f'2020-01-02 03:04:05.{n:09d} +0000' for n in fields) + '\n'


def trace_record(i, *sample):
    accesses = {1: [('cat',f1)], 2: [('cat',f1)], 7: [('cat',f2)], 10: [('cat',f3)],
                14: [('cat',f3)], 15: [('cat',f3)], 18: [('ls',d), ('cat',f3)]}
    return ''.join(f'access\t{cmd}\t{p}\n' for cmd, p in accesses.get(i, [])) + encode(i,*sample)


def check_mountinfo():
    from observe_atime import mount_phase
    def entry(opts='rw,relatime', super_opts='rw'):
        return f'42 11 0:27 / /mnt/scratch {opts} shared:2 - fuse s8 {super_opts},user_id=0'
    other = entry().replace('42 ', '142 ', 1)
    def phase(lines):
        return mount_phase([other, *lines], '42', 'fuse', 's8', '/mnt/scratch')
    for opts, super_opts, expected in [('rw,relatime', 'rw', 'rel-rw'), ('rw,relatime,nodiratime', 'rw', 'nodi-rw'),
                                       ('rw,noatime', 'rw', 'no-rw'), ('rw,nodev', 'rw', 'strict-rw'),
                                       ('ro', 'rw', 'strict-ro'), ('rw', 'ro', 'strict-ro'),
                                       ('ro,noatime', 'rw', 'no-ro'), ('rw,noatime', 'ro', 'no-ro')]:
        assert phase([entry(opts, super_opts)]) == expected
    for bad in [[], [entry(), entry()], [entry().replace(' s8 ', ' rootfs ')],
                [entry().replace(' - fuse ', ' - tmpfs ')], [entry().replace('/mnt/scratch', '/mnt')],
                [entry().replace(' / ', ' /subdir ')], [entry('rw,ro')], [entry('rw', '')],
                [entry('rw,relatime,noatime')], [entry('ro,relatime')], [entry('ro,relatime,noatime')],
                [entry('ro,noatime,nodiratime')], [entry('ro,noatime,strictatime')]]:
        try:
            phase(bad)
        except ValueError:
            continue
        raise AssertionError(('accepted wrong mount', bad))


def capture_replay(checker, suite):
    """Use the pinned row's accesses and comparisons; substitute mounts and stat."""
    checker, suite = Path(checker).resolve(), Path(suite).resolve()
    with tempfile.TemporaryDirectory() as work:
        base = Path(work); common = base/'common'; common.mkdir(); (common/'filter').touch()
        helpers = base/'src'; helpers.mkdir(); observe = helpers/'tidefs-observe-atime'
        observe.write_text('#!' + shutil.which('bash') + '''
set -eu
n=$(<"$case_dir/count"); n=$((n+1)); echo "$n" > "$case_dir/count"
line=$(sed -n "${n}p" "$case_dir/samples")
IFS=$'\\t' read -r fs src phase p stamps <<< "$line"
[[ "$1" == "$fs" && "$2" == "$src" && "$3/$p" == "$4" ]] || exit 2
printf '%s\\n' "$line"
'''); observe.chmod(0o755)
        (common/'preamble').write_text('''
_begin_fstest() { :; }; _supported_fs() { :; }; _require_scratch() { :; }
_require_atime() { :; }; _require_relatime() { :; }; _scratch_mkfs() { :; }
_scratch_mount() { :; }; _scratch_cycle_mount() { :; }; _scratch_unmount() { :; }
sleep() { :; }; _fail() { exit 1; }
stat() { local record; record=$("$here/src/tidefs-observe-atime" "$FSTYP" "$SCRATCH_DEV" "$SCRATCH_MNT" "${!#}") || return; printf '%s\\n' "${record##*$'\\t'}"; }
fixture_access() {
    local n=$(<"$case_dir/accesses"); echo "$((n+1))" > "$case_dir/accesses"
    if [[ $((n+1)) == "$fault" ]]; then return 17; fi
    command "$@"
}
cat() { fixture_access cat "$@"; }; ls() { fixture_access ls "$@"; }
''')
        baseline = None
        for capture, fault in [(0,0), *((1,n) for n in range(9))]:
            c = base/f'run-{capture}-{fault}'; c.mkdir(); scratch = c/'scratch'; scratch.mkdir()
            (c/'count').write_text('0'); (c/'accesses').write_text('0')
            (c/'samples').write_text(''.join(encode(i,*s) for i,s in enumerate(samples)))
            env = dict(os.environ, here=str(base), FSTYP='fuse', SCRATCH_DEV='s8', SCRATCH_MNT=str(scratch),
                       seqres=str(c/'003'), case_dir=str(c), fault=str(fault), TIDEFS_CAPTURE_ATIME=str(capture))
            trace = c/'003.atime'
            if fault:
                trace.write_bytes((base/'run-1-0'/'003.atime').read_bytes())
            out = subprocess.check_output(['bash', suite/'tests/generic/003'], cwd=base, env=env, timeout=30)
            assert (c/'count').read_text().strip() == '20' and (c/'accesses').read_text().strip() == '8'
            if not capture:
                baseline = out
                assert out == b'Silence is golden\n' and not trace.exists()
                continue
            assert out == baseline
            assert trace.exists() == (fault == 0) and not (c/'003.atime.part').exists()
            result = subprocess.run([checker,trace,'fuse','s8'],capture_output=True)
            assert result.returncode == (2 if fault else 0), (fault, result.returncode, result.stderr)
        print('Packaged generic/003: tracked eight original accesses without changing row output; unsuccessful reads are inconclusive')


def main(executable):
    check_mountinfo()
    with tempfile.TemporaryDirectory() as work:
        trace = Path(work) / '003.atime'
        def expect(text, rc, fs='fuse', src='s8'):
            trace.write_text(text)
            result = subprocess.run([executable, trace, fs, src], capture_output=True)
            if result.returncode != rc:
                raise AssertionError((result.returncode, result.stderr, text))
        rows = [trace_record(i, *s) for i, s in enumerate(samples)]
        good = ''.join(rows)
        expect(good, 0)
        legacy = ''.join(encode(i,*s) for i,s in enumerate(samples))
        expect(legacy, 2)
        expect(legacy.replace('.000000001', '.000000002', 1), 2)
        expect(good.replace('access\tls\tdir2\n', ''), 2)
        access = 'access\tcat\tdir1/file1\n'
        expect(access + good.replace(access, '', 1), 2)  # same path, wrong stat site
        expect(good.replace(access, access * 2, 1), 2)
        expect(good.replace('access\tcat\tdir2/file3', 'access\tcat\tdir1/file1', 1), 2)
        expect(good.replace('access\tls\tdir2\naccess\tcat\tdir2/file3',
                            'access\tcat\tdir2/file3\naccess\tls\tdir2'), 2)
        # Complete timestamps from a substituted policy explain why this is not a pass.
        changed_policy = good.replace('strict-ro', 'no-ro')
        expect(changed_policy, 3)
        expect(changed_policy, 2, src='different-scratch')
        expect(good.replace('strict-ro', 'no-ro', 1), 2)
        expect(changed_policy.replace('strict-rw', 'no-ro', 1), 2)
        expect(changed_policy[:changed_policy.rfind('\n', 0, -1) + 1], 2)
        expect(good, 2, src='different-scratch')
        expect(good, 2, fs='tidefs')
        k7 = good.replace('fuse\ts8\t', 'tidefs\t/dev/vdc\t')
        expect(k7, 0, fs='tidefs', src='/dev/vdc')
        expect(good.replace('fuse\ts8', 'fuse\tother', 1), 2)
        for i, mode in enumerate(phases):
            changed = 'no-rw' if mode != 'no-rw' else 'rel-rw'
            expect(''.join(rows[:i] + [rows[i].replace(mode, changed)] + rows[i+1:]), 2)
        expect(good.replace('2020-01-02', '2000-02-29'), 0)
        for i, (p, ref, fields) in enumerate(samples):
            if ref == 0:
                continue
            for j, prev in enumerate(samples[ref - 1][2]):
                changed = list(fields)
                changed[j] = prev if fields[j] != prev else 99
                mutated = ''.join(rows[:i] + [trace_record(i, p, ref, changed)] + rows[i+1:])
                expect(mutated, 1)
                expect(mutated.replace('strict-ro', 'no-ro'), 2)
        wrong = rows[0] + rows[0] + ''.join(rows[2:])
        for bad in ['', good[:-1], ''.join(rows[:-1]), good + rows[-1],
                    wrong[:-1], wrong + rows[-1], wrong.replace('dir1/file1_renamed','dir1/file1'),
                    wrong.replace(rows[-1], 'dir2/file3\t;;\n'),
                    good.replace('2020-01-02', '1900-02-29'), good.replace('03:04:05','24:04:05'),
                    good.replace('dir1/file1_renamed', 'dir1/file1'),
                    good.replace(rows[-1], 'dir2/file3\t;;\n'),
                    good.replace('+0000', '-0100'), good.replace('.000000001', '.00')]:
            expect(bad, 2)
        # A wrong timestamp on the wrong filesystem cannot convict TideFS.
        expect(wrong.replace('strict-ro', 'strict-rw'), 2)
    print('generic/003: matched both configured scratch carriers; 39 field contradictions failed under the requested policy; final ro,noatime distinguished only with complete matching timestamps')

if __name__ == '__main__':
    if len(sys.argv) == 3: capture_replay(*sys.argv[1:])
    else: main(sys.argv[1])
