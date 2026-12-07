# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the guest row verdicts and FUSE serial-log consumer without a VM."""
import os
from pathlib import Path
import subprocess
import tempfile
import textwrap

repo = Path(__file__).resolve().parents[2]
source = (repo / 'nix/vm/fuse-xfstests-validation.nix').read_text()
init = source.split("<< 'INITSCRIPT'\n", 1)[1].split('\nINITSCRIPT\n', 1)[0].replace("''${", '${')
records = init[init.index('PASSED=0\n'):init.index('MNT=/mnt/tidefs\n', init.index('classify_notrun() {'))]
loop = init[init.index('    # Run each test individually'):init.index('\nelif [ "$MOUNTED" -eq 1 ] && [ ! -x /bin/xfstests-check ]; then')]
loop = loop.replace('/etc/xfstests-single-pass.awk', '"$parser"')
stubs = '''
ROW_CLEANUP_FAILED=0
xfstests_timeout_for() { echo 120; }
run_cleanup_xfstests_test_bounded() { :; }
run_xfstests_check_bounded() {
    : > "$3"
    printf '\\ndate\\nRan: %s\\nPassed all 1 tests\\n' "$1" > "$2/check.log"
    if [ "$1" = generic/007 ]; then
        case $scenario in
            bad_log) echo 'wrong row' > "$2/check.log" ;;
            skip|unsupported|nonzero|wrong_skip|no_reason|empty_reason)
                printf '\\ndate\\nRan: %s\\nNot run: %s\\nPassed all 1 tests\\n' "$1" "$1" > "$2/check.log"
                echo "$scenario" > "$2/$1.notrun"
                case $scenario in
                    nonzero) return 1 ;;
                    wrong_skip) sed 's|generic/007|generic/008|g' "$2/check.log" > "$2/wrong"; mv "$2/wrong" "$2/check.log" ;;
                    no_reason) rm "$2/$1.notrun" ;;
                    empty_reason) : > "$2/$1.notrun" ;;
                esac ;;
            stdout_skip) echo '[not run] unsupported' > "$3" ;;
            stray_reason) echo unsupported > "$2/$1.notrun" ;;
            bad_output) touch "$2/$1.out.bad" ;;
        esac
    fi
}
'''

# Keep the real dispatch and expected-device arguments. Substitute only the
# checker executables at the boundary, not the function which selects them.
witness = init[init.index('    check_row_witness() {'):init.index('    run_xfstests_check_bounded() {')]
witness = witness.replace('${xfstests}/lib/xfstests/src/', '"$fixture_helpers"/')


def check(scenario, checker_rc, expected, rows=('generic/007',)):
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        (root/'results').mkdir()
        calls = root/'calls'; calls.touch()
        for name in ('nametest','zerorange','extentmap','collapse'):
            probe = root/('tidefs-check-' + name)
            probe.write_text('#!/bin/sh\necho ' + name + ' >> "$calls"\n' + (
                'test "$#" = 1 || exit 99; exit "$checker_rc"\n' if name == 'nametest' else
                '[ "$#" = 4 ] && [ "$2" = fuse ] && [ "$3" = "$TEST_DEV" ] && [ "$4" = "$TEST_DIR" ]\n'))
            probe.chmod(0o700)
        env = dict(os.environ, fixture_helpers=str(root), MNT=str(root/'pool'), RESULTS=str(root/'results'), calls=str(calls),
                   parser=str(repo/'scripts/xfstests-single-pass.awk'), scenario=scenario, checker_rc=str(checker_rc))
        proc = subprocess.run(['sh', '-s'], input=records + stubs + witness + loop.replace('__XFSTESTS_TESTS__', ' '.join(rows)),
                              capture_output=True, text=True, env=env, check=True)
        reduced = subprocess.run(['awk', '-f', repo/'scripts/xfstests-guest-rows.awk'], input=proc.stdout,
                                 capture_output=True, text=True, check=True)
        actual = dict(line.split('\t')[:2] for line in reduced.stdout.splitlines())
        want = {'xfstests_' + row: (expected if row == 'generic/007' else 'pass') for row in rows}
        verified = sum(v == 'pass' for v in want.values())
        if rows and verified == len(rows):
            want['xfstests_summary'] = 'pass'
        assert actual == want, (scenario, checker_rc, actual, want, proc.stdout)
        assert f'xfstests rows: {len(rows)} attempted, {verified} verified' in proc.stdout, proc.stdout
        assert calls.read_text().splitlines() == [
            {'generic/007':'nametest', 'generic/008':'zerorange', 'generic/009':'extentmap', 'generic/012':'collapse'}[row] for row in rows
            if row != 'generic/007' or scenario == 'witness'], (scenario, calls.read_text())


check('witness', 0, 'pass')
check('witness', 1, 'fail')
check('witness', 2, 'blocked', ('generic/007', 'generic/008', 'generic/009', 'generic/012'))
check('witness', 127, 'blocked')
check('bad_log', 0, 'blocked')
check('skip', 0, 'skip')
check('unsupported', 0, 'unsupported')
for fault in ('nonzero', 'wrong_skip', 'no_reason', 'empty_reason', 'stdout_skip', 'stray_reason'):
    check(fault, 0, 'blocked')
check('bad_output', 0, 'fail')
check('witness', 0, 'pass', ())
print('FUSE serial verdicts: only a nonempty, fully verified set publishes a summary pass')

# Exercise the kernel guest's actual skip/pass branches, with the same awk
# decoder used in the image. Substitute the Nix store paths, not the verdict.
k7 = (repo/'nix/vm/k7-vfs-xfstests-nixos-test.nix').read_text()
start = k7.index('            elif not os.path.lexists(bad_path)')
end = k7.index('            elif "no qualified output"', start)
decision = textwrap.dedent(k7[start:end]).replace('elif ', 'if ', 1)
decision = decision.replace('${pkgs.gawk}/bin/awk', 'awk').replace('${xfstests}', '/xfstests')
decision = decision.replace('/etc/tidefs/xfstests-single-pass.awk', str(repo/'scripts/xfstests-single-pass.awk'))
with tempfile.TemporaryDirectory() as work:
    pool_dev = '/dev/vdb'; scratch_dev = '/dev/vdc'
    test_name = 'generic/008'; results_dir = work; guest_log_path = work; duration = 0
    base = Path(work); check_log = base/'check.log'; bad_path = base/'008.out.bad'; notrun_path = base/'008.notrun'
    passed = '\ndate\nRan: generic/008\nPassed all 1 tests\n'
    skipped = passed.replace('Passed all', 'Not run: generic/008\nPassed all')
    def run(cmd):
        if cmd[0] == 'awk':
            return subprocess.run(cmd, capture_output=True).returncode, ''
        kind = {'generic/008':'zerorange', 'generic/009':'extentmap', 'generic/012':'collapse'}[test_name]
        assert cmd[:2] == ['/xfstests/lib/xfstests/src/tidefs-check-' + kind, os.path.join(work,test_name+'.'+kind)], cmd
        assert cmd[2:] == ['tidefs',pool_dev,'/mnt/tidefs'], cmd
        calls.append(cmd); return 0, ''
    def record(name, status, *args, **kwargs):
        assert name == test_name
        recorded.append(status)
    def clear_active_xfstest(name): pass
    def classify_notrun(reason): return 'unsupported' if 'unsupported' in reason else 'skip'
    for check_text,rc,reason,expected in (
            (passed,0,None,'pass'), (passed.replace('008','007'),0,None,'harness-fail'),
            (skipped,0,'skip','skip'), (skipped,0,'unsupported','unsupported'),
            (skipped.replace('008','007'),1,'unsupported','harness-fail'),
            (skipped.replace('008','007'),0,'unsupported','harness-fail'),
            (skipped,1,'unsupported','harness-fail'), (passed,0,'skip','harness-fail'),
            (skipped,0,None,'harness-fail'), (skipped,0,' \n','harness-fail')):
        check_log.write_text(check_text); notrun_path.unlink(missing_ok=True); notrun_text = reason or ''
        if reason is not None: notrun_path.write_text(reason)
        recorded, calls = [], []
        exec(decision)
        assert recorded == [expected] and bool(calls) == (expected == 'pass'), (rc, reason, recorded, calls)
    for number in ('009', '012'):
        test_name = 'generic/' + number; check_text = passed.replace('008',number); rc = 0
        check_log.write_text(check_text); notrun_path.unlink(missing_ok=True); notrun_text = ''
        recorded, calls = [], []; exec(decision)
        assert recorded == ['pass'] and len(calls) == 1
print('Kernel guest: wrong-row, incomplete and nonzero skip evidence cannot suppress a failed check')
