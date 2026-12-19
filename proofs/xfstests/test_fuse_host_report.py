# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the FUSE wrapper's actual host reporting after a VM exits."""
import json
from pathlib import Path
import shlex
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / 'nix/vm/fuse-xfstests-validation.nix').read_text()
REPORT = SOURCE.split('    # ── Parse validation rows from boot log', 1)[1].split("\n  '';", 1)[0]
REPORT = '    # ── Parse validation rows from boot log' + REPORT
REPORT = REPORT.replace('${pkgs.gawk}/bin/awk', 'awk').replace(
    '${../../scripts/xfstests-guest-rows.awk}', str(ROOT / 'scripts/xfstests-guest-rows.awk')).replace(
    '${pkgs.python3}/bin/python3', 'python3')

ROW = 'xfstests_generic/009'
PASS = f'TIDEFS-ROW PASS: {ROW}\n'
FAIL = f'TIDEFS-ROW FAIL: {ROW} -- mismatch\n'
SKIP = f'TIDEFS-ROW SKIP: {ROW} -- unavailable prerequisite\n'
ACTIVE = '=== Running generic/009 ===\n'
DONE = 'TIDEFS_FUSE_XFSTESTS_DONE\n'


def check(label, serial, vm_status, timed_out, want_rc, want_rows, *, literal_paths=False,
          expected_detail=None):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        original = b'kernel_version=fixture\n' + (serial.encode() if isinstance(serial, str) else serial)
        (workspace / 'serial.log').write_bytes(original)
        out = workspace / ('publish "scratch" \u03bb \\ reports' if literal_paths else 'publish')
        output = out / 'validation.json'
        kernel = '/fixture/vmlinux "debug"\t\\name' if literal_paths else '/fixture/vmlinux'
        image = '/fixture/bzImage "debug"\\name' if literal_paths else '/fixture/bzImage'
        out.mkdir()
        harness = '''
set -euo pipefail
RUN_DIR=$PWD
VAL_LOG=$PWD/serial.log
JSON_OUT=$3
QEMU_RC=$1
QEMU_TIMED_OUT=$2
TIMEOUT_SEC=30
TEST_LIST=generic/009
TEST_SCOPE=fixture
HAS_KVM=0
KERNEL_IMG=$4
KERNEL_VMLINUX=$5
PANIC_ON_WARN_MODE=0
CRASHDUMP_MODE=0
QEMU_MEMORY_MB=512
STORE_IMAGE_MB=128
'''
        result = subprocess.run(['bash', '-s', '--', str(vm_status), str(int(timed_out)),
                                 str(output), image, kernel],
                                cwd=workspace, input=(harness + REPORT).encode(),
                                capture_output=True, timeout=10)
        assert result.returncode == want_rc, (label, result.returncode, result.stdout, result.stderr)
        report = json.loads(output.read_bytes())
        manifest = json.loads((out / 'validation-manifest.json').read_text())
        assert report['kernel_vmlinux'] == kernel and report['kernel_image'] == Path(image).name
        assert manifest['primary_artifact'] == str(output)
        assert manifest['log'] == manifest['validation'][0]['log'] == str(out / 'qemu-boot.log')
        command = shlex.split(manifest['validation'][0]['command'])
        assert command == ['nix', 'run', '.#fuse-xfstests-validation', '--', '--tests',
                           'generic/009', '--output', str(output)], command
        assert len(report['rows']) == len(want_rows), (label, report)
        actual = {row['test_name']: next(iter(row['outcome'])) for row in report['rows']}
        assert actual == want_rows, (label, actual, want_rows)
        if expected_detail is not None:
            record = next(row for row in report['rows'] if row['test_name'] == ROW)
            assert record['outcome'][want_rows[ROW]] == expected_detail, (label, record)
        if 'guest_completion' in actual:
            record = next(row for row in report['rows'] if row['test_name'] == 'guest_completion')
            assert record['outcome']['blocked'] == 'guest did not emit the completion marker'
        if 'qemu_exit' in actual:
            record = next(row for row in report['rows'] if row['test_name'] == 'qemu_exit')
            assert record['outcome']['blocked'] == f'QEMU exited with status {vm_status}'
        if 'qemu_timeout' in actual:
            record = next(row for row in report['rows'] if row['test_name'] == 'qemu_timeout')
            assert record['outcome']['blocked'] == 'QEMU did not complete within 30s'
        counts = {key: list(actual.values()).count(value) for key, value in (
            ('passed', 'pass'), ('failed', 'fail'), ('blocked', 'blocked'),
            ('skipped', 'skip'), ('unsupported', 'unsupported'))}
        assert report['summary'] == counts, (label, report)
        assert manifest['counters'] == dict(counts, total=len(want_rows)), (label, manifest)
        assert manifest['verdict'] == ('go', 'no-go', 'blocked')[want_rc], (label, manifest)
        assert manifest['validation'][0]['result'] == ('passed', 'failed', 'blocked')[want_rc], (label, manifest)
        assert f"VALIDATION: {('PASS', 'FAIL', 'BLOCKED')[want_rc]}".encode() in result.stdout, (label, result.stdout)
        assert (out / 'qemu-boot.log').read_bytes().startswith(original), label


check('clean completion', ACTIVE + PASS + DONE, 0, False, 0, {ROW: 'pass'})
check('clean skip', ACTIVE + SKIP + DONE, 0, False, 0, {ROW: 'skip'})
check('failed VM after verified row', ACTIVE + PASS + DONE, 23, False, 2, {ROW: 'pass', 'qemu_exit': 'blocked'})
check('timeout after verified row despite zero exit', ACTIVE + PASS + DONE, 0, True, 2,
      {ROW: 'pass', 'qemu_timeout': 'blocked'})
check('timeout before any row started', '', 143, True, 2,
      {ROW: 'blocked', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'})
check('timeout during unfinished row', ACTIVE, 143, True, 1,
      {ROW: 'fail', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'})
check('row failure survives VM failure', ACTIVE + FAIL, 23, False, 1, {ROW: 'fail', 'qemu_exit': 'blocked'})
check('clean exit without completion', ACTIVE + PASS, 0, False, 2,
      {ROW: 'pass', 'guest_completion': 'blocked'})
check('marker in ordinary log text', ACTIVE + PASS + 'echo ' + DONE + DONE.rstrip() + ' extra\n',
      0, False, 2, {ROW: 'pass', 'guest_completion': 'blocked'})
check('serial CRLF marker', ACTIVE + PASS + DONE.replace('\n', '\r\n'), 0, False, 0, {ROW: 'pass'})
check('row failure survives missing completion', ACTIVE + FAIL, 0, False, 1,
      {ROW: 'fail', 'guest_completion': 'blocked'})
check('literal report paths', ACTIVE + PASS + DONE, 0, False, 0, {ROW: 'pass'}, literal_paths=True)
diagnostic = 'failure at "λ" \\ '
check('UTF-8 diagnostic', (ACTIVE + FAIL.replace('mismatch', diagnostic) + PASS + DONE),
      0, False, 1, {ROW: 'fail'}, expected_detail=diagnostic)
check('byte-truncated diagnostic after a pass',
      (ACTIVE + PASS + f'TIDEFS-ROW FAIL: {ROW} -- ' + diagnostic).encode() + b'\xe2\x82\n' + DONE.encode(),
      0, False, 1, {ROW: 'fail'}, expected_detail=diagnostic + '\ufffd')
print('FUSE host report: row outcomes, guest completion, literal paths, and diagnostic bytes checked')
