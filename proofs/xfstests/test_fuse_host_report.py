# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the FUSE wrapper's actual host reporting after a VM exits."""
import json
from pathlib import Path
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / 'nix/vm/fuse-xfstests-validation.nix').read_text()
REPORT = SOURCE.split('    # ── Parse validation rows from boot log', 1)[1].split("\n  '';", 1)[0]
REPORT = '    # ── Parse validation rows from boot log' + REPORT
REPORT = REPORT.replace('${pkgs.gawk}/bin/awk', 'awk').replace(
    '${../../scripts/xfstests-guest-rows.awk}', str(ROOT / 'scripts/xfstests-guest-rows.awk'))

ROW = 'xfstests_generic/009'
PASS = f'TIDEFS-ROW PASS: {ROW}\n'
FAIL = f'TIDEFS-ROW FAIL: {ROW} -- mismatch\n'
SKIP = f'TIDEFS-ROW SKIP: {ROW} -- unavailable prerequisite\n'
ACTIVE = '=== Running generic/009 ===\n'


def check(label, serial, vm_status, timed_out, want_rc, want_rows):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        original = 'kernel_version=fixture\n' + serial
        (workspace / 'serial.log').write_text(original)
        (workspace / 'publish').mkdir()
        harness = '''
set -euo pipefail
RUN_DIR=$PWD
VAL_LOG=$PWD/serial.log
JSON_OUT=$PWD/publish/validation.json
QEMU_RC=$1
QEMU_TIMED_OUT=$2
TIMEOUT_SEC=30
TEST_LIST=generic/009
TEST_SCOPE=fixture
HAS_KVM=0
KERNEL_IMG=/fixture/bzImage
KERNEL_VMLINUX=/fixture/vmlinux
PANIC_ON_WARN_MODE=0
CRASHDUMP_MODE=0
QEMU_MEMORY_MB=512
STORE_IMAGE_MB=128
'''
        result = subprocess.run(['bash', '-s', '--', str(vm_status), str(int(timed_out))],
                                cwd=workspace, input=harness + REPORT, text=True,
                                capture_output=True, timeout=10)
        assert result.returncode == want_rc, (label, result.returncode, result.stdout, result.stderr)
        out = workspace / 'publish'
        report = json.loads((out / 'validation.json').read_text())
        manifest = json.loads((out / 'validation-manifest.json').read_text())
        assert len(report['rows']) == len(want_rows), (label, report)
        actual = {row['test_name']: next(iter(row['outcome'])) for row in report['rows']}
        assert actual == want_rows, (label, actual, want_rows)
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
        assert f"VALIDATION: {('PASS', 'FAIL', 'BLOCKED')[want_rc]}" in result.stdout, (label, result.stdout)
        assert (out / 'qemu-boot.log').read_text().startswith(original), label


check('clean completion', ACTIVE + PASS, 0, False, 0, {ROW: 'pass'})
check('clean skip', ACTIVE + SKIP, 0, False, 0, {ROW: 'skip'})
check('failed VM after verified row', ACTIVE + PASS, 23, False, 2, {ROW: 'pass', 'qemu_exit': 'blocked'})
check('timeout after verified row despite zero exit', ACTIVE + PASS, 0, True, 2,
      {ROW: 'pass', 'qemu_timeout': 'blocked'})
check('timeout before any row started', '', 143, True, 2,
      {ROW: 'blocked', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'})
check('timeout during unfinished row', ACTIVE, 143, True, 1,
      {ROW: 'fail', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'})
check('row failure survives VM failure', ACTIVE + FAIL, 23, False, 1, {ROW: 'fail', 'qemu_exit': 'blocked'})
print('FUSE host report: incomplete VM exits cannot publish a pass or erase verified row evidence')
