# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the FUSE wrapper's actual host reporting after a VM exits."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / 'nix/vm/fuse-xfstests-validation.nix').read_text()
REPORT = SOURCE.split('    # ── Parse validation rows from boot log', 1)[1].split("\n  '';", 1)[0]
REPORT = '    # ── Parse validation rows from boot log' + REPORT
REPORT = REPORT.replace('${pkgs.gawk}/bin/awk', 'awk').replace(
    '${../../scripts/xfstests-guest-rows.awk}', str(ROOT / 'scripts/xfstests-guest-rows.awk')).replace(
    '${pkgs.python3}/bin/python3', 'python3').replace("''${", '${')

if sys.platform == 'darwin':
    # BSD cp has no -T. For the static-path host fixtures, emulate its
    # no-directory rule and leave ordinary copy behavior to BSD cp.
    exact_cp = r'''
fixture_exact_cp() {
  [ "$#" -eq 4 ] && [ "$1" = -T ] && [ "$2" = -- ] || return 99
  [ ! -d "$4" ] && cp -- "$3" "$4"
}
'''
    REPORT = exact_cp + REPORT.replace('${pkgs.coreutils}/bin/cp', 'fixture_exact_cp')
else:
    REPORT = REPORT.replace('${pkgs.coreutils}/bin/cp', 'cp')

# Run the actual launcher up to environment preflight. Package paths are
# inert stand-ins: neither the original nor the replay may start a VM.
CONFIG = SOURCE.split('    DEFAULT_KERNEL_IMG=', 1)[1].split('    # ── Environment preflight', 1)[0]
CONFIG = '    DEFAULT_KERNEL_IMG=' + CONFIG
CONFIG = re.sub(r"(?<!'')\$\{[^\n]*?\}", '/fixture-package', CONFIG).replace("''${", '${')
CAPTURE_SETTINGS = r'''
printf '%s\0' "$TEST_LIST" "$JSON_OUT" "$TIMEOUT_SEC" "$PER_TEST_TIMEOUT_SEC" \
  "$GENERIC_013_TIMEOUT_SEC" "$QEMU_MEMORY_MB" "$STORE_IMAGE_MB" \
  "$PANIC_ON_WARN_MODE" "$CRASHDUMP_MODE" "$CRASH_BIN" "$TMPDIR" \
  "$KERNEL_IMG" "$KERNEL_VMLINUX" "$MODULE_DIR" "$TRACE_XFSTESTS" "$KEEP_TMP" >"$SETTINGS_FILE"
'''
PREFIX = 'TIDEFS_FUSE_XFSTESTS_'
# Run the host's actual timeout comparison without starting the VM. Keep
# the fake clock local so it cannot change the publication timestamp below.
START_CLOCK = next(line for line in SOURCE.splitlines() if line.strip().startswith('QEMU_STARTED_AT='))
TIMEOUT_CHECK = next(line for line in SOURCE.splitlines() if line.strip().startswith('if [ "$((now - QEMU_STARTED_AT))"'))
SHELL_MAX = 2**63 - 1


def replay_command(command, workspace, settings):
    # Different ambient defaults expose any setting missing from the command.
    env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
    env.update({PREFIX + key: '999' for key in (
        'TIMEOUT', 'PER_TEST_TIMEOUT', 'GENERIC_013_TIMEOUT', 'QEMU_MEMORY_MB', 'STORE_IMAGE_MB',
        'PANIC_ON_WARN', 'CRASHDUMP', 'CRASH_BIN', 'TMPDIR', 'KERNEL_IMG', 'KERNEL_VMLINUX', 'MODULE_DIR')})
    stub = workspace / 'nix'
    stub.write_text('''#!/bin/sh
set -eu
[ "$1" = run ] && [ "$2" = .#fuse-xfstests-validation ] && [ "$3" = -- ] || exit 99
shift 3
exec bash ./capture-settings "$@"
''')
    stub.chmod(0o700)
    env.update(PATH=f'{workspace}{os.pathsep}{env["PATH"]}', LC_ALL='C', SETTINGS_FILE=str(settings))
    return subprocess.run(['sh', '-ec', command], cwd=workspace, env=env,
                          capture_output=True, timeout=10)


ROW = 'xfstests_generic/009'
PASS = f'TIDEFS-ROW PASS: {ROW}\n'
FAIL = f'TIDEFS-ROW FAIL: {ROW} -- mismatch\n'
SKIP = f'TIDEFS-ROW SKIP: {ROW} -- unavailable prerequisite\n'
ACTIVE = '=== Running generic/009 ===\n'
DONE = 'TIDEFS_FUSE_XFSTESTS_DONE\n'


def check(label, serial, vm_status, timed_out, want_rc, want_rows, *, literal_paths=False,
          expected_detail=None, auto_timeout=False, requested='generic/009', output_name='validation.json',
          launch_overrides=None, explicit_timeout='30', effective_timeout=None, existing_output=False):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        original = b'kernel_version=fixture\n' + (serial.encode() if isinstance(serial, str) else serial)
        (workspace / 'serial.log').write_bytes(original)
        out = workspace / ('publish "scratch" \u03bb \\ reports' if literal_paths else 'publish')
        output = out / output_name
        kernel = '/fixture/vmlinux "debug"\t\\name' if literal_paths else '/fixture/vmlinux'
        image = '/fixture/bzImage "debug"\\name' if literal_paths else '/fixture/bzImage'
        out.mkdir()
        if existing_output:
            output.write_bytes(b'previous report')
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        original_settings = workspace / 'original-settings'
        replayed_settings = workspace / 'replayed-settings'
        env.update(LC_ALL='C', SETTINGS_FILE=str(original_settings),
                   FIXTURE_QEMU_RC=str(vm_status), FIXTURE_QEMU_TIMED_OUT=str(int(timed_out)))
        overrides = dict(KERNEL_IMG=image, KERNEL_VMLINUX=kernel, PER_TEST_TIMEOUT='113',
                         GENERIC_013_TIMEOUT='701', TIMEOUT='5', QEMU_MEMORY_MB='512',
                         STORE_IMAGE_MB='128', PANIC_ON_WARN='1', CRASHDUMP='0')
        if literal_paths:
            overrides.update(MODULE_DIR="/fixture/module 'tree' λ", TMPDIR=str(workspace / 'scratch space'),
                             CRASH_BIN='/fixture/crash "debug"\\name')
        overrides.update(launch_overrides or {})
        env.update({PREFIX + key: value for key, value in overrides.items()})
        args = ['--tests', requested, '--output', str(output)]
        if not auto_timeout:
            args += ['--timeout', explicit_timeout]
        if literal_paths:
            args += ['--trace-xfstests', '--keep-tmp']
        launcher = 'set -euo pipefail\n' + CONFIG + CAPTURE_SETTINGS
        (workspace / 'capture-settings').write_text(launcher)
        harness = '''
RUN_DIR=$PWD
VAL_LOG=$PWD/serial.log
QEMU_RC=$FIXTURE_QEMU_RC
QEMU_TIMED_OUT=$FIXTURE_QEMU_TIMED_OUT
HAS_KVM=0
'''
        harness += ('(date() { echo 1000; }; ' + START_CLOCK + '\nnow=1000\n' + TIMEOUT_CHECK
                    + '\n  echo "expired at launch"; exit 3\nfi)\n')
        result = subprocess.run(['bash', '-s', '--', *args], env=env,
                                cwd=workspace, input=(launcher + harness + REPORT).encode(),
                                capture_output=True, timeout=10)
        assert result.returncode == want_rc, (label, result.returncode, result.stdout, result.stderr)
        report = json.loads(output.read_bytes())
        manifest = json.loads((out / 'validation-manifest.json').read_text())
        assert report['kernel_vmlinux'] == kernel and report['kernel_image'] == Path(image).name
        assert manifest['primary_artifact'] == str(output)
        assert manifest['log'] == manifest['validation'][0]['log'] == str(out / 'qemu-boot.log')
        command = manifest['validation'][0]['command']
        replay = replay_command(command, workspace, replayed_settings)
        assert replay.returncode == 0, (label, command, replay.stderr)
        before = original_settings.read_bytes().decode().split('\0')[:-1]
        after = replayed_settings.read_bytes().decode().split('\0')[:-1]
        assert before == after, (label, before, after)
        seconds = effective_timeout if effective_timeout is not None else (1474 if auto_timeout else 30)
        assert before[2:7] == list(map(str, (seconds, int(overrides['PER_TEST_TIMEOUT']), 701, 512, 128))), (label, before)
        for artifact in (report, manifest):
            assert (artifact['qemu_memory_mb'], artifact['store_image_mb']) == (512, 128), (label, artifact)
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


def check_reserved_output(name, *, crashdump=False, existing=False):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        out = workspace / 'publish'
        output = out / name
        if existing:
            out.mkdir()
            output.write_bytes(b'previous report')
        settings = workspace / 'passed-preflight'
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        env.update(LC_ALL='C', SETTINGS_FILE=str(settings))
        env[PREFIX + 'CRASHDUMP'] = str(int(crashdump))
        # Reaching the settings capture means the launcher would enter host
        # preflight. Rejected arguments must not reach it or touch the output.
        launcher = 'set -euo pipefail\n' + CONFIG + CAPTURE_SETTINGS
        result = subprocess.run(['bash', '-s', '--', '--output', str(output)], env=env,
                                cwd=workspace, input=launcher.encode(), capture_output=True, timeout=10)
        assert result.returncode == 2, (name, result)
        assert b'--output filename is reserved for a validation sidecar:' in result.stderr, (name, result)
        assert not settings.exists(), (name, result)
        if existing:
            assert list(out.iterdir()) == [output] and output.read_bytes() == b'previous report', name
        else:
            assert not out.exists(), name


def check_invalid_output_path(path):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        directory = workspace / 'publish' / 'validation.json'
        directory.mkdir(parents=True)
        previous = directory / 'validation.json'
        previous.write_bytes(b'previous report')
        settings = workspace / 'passed-preflight'
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        env.update(LC_ALL='C', SETTINGS_FILE=str(settings))
        args = ['--output'] if path is None else ['--output', path]
        launcher = 'set -euo pipefail\n' + CONFIG + CAPTURE_SETTINGS
        result = subprocess.run(['bash', '-s', '--', *args], env=env, cwd=workspace,
                                input=launcher.encode(), capture_output=True, timeout=10)
        assert result.returncode == 2, (path, result)
        assert b'--output requires a JSON file path' in result.stderr, (path, result)
        assert not settings.exists(), (path, result)
        assert list(workspace.iterdir()) == [directory.parent], path
        assert list(directory.parent.iterdir()) == [directory], path
        assert list(directory.iterdir()) == [previous] and previous.read_bytes() == b'previous report', path


def check_output_becomes_directory(row, want_rc, want_outcome):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        output = workspace / 'publish' / 'validation.json'
        previous = output / 'validation.json'
        serial = workspace / 'serial.log'
        serial.write_text('kernel_version=fixture\n' + ACTIVE + row + DONE)
        # Admit a valid path, then simulate a directory appearing while the
        # guest was running. Only the exact primary path may be written.
        harness = r'''
mkdir -p "$JSON_OUT"
printf '%s' 'previous report' > "$JSON_OUT/validation.json"
RUN_DIR=$PWD
VAL_LOG=$PWD/serial.log
QEMU_RC=0
QEMU_TIMED_OUT=0
HAS_KVM=0
'''
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        launcher = 'set -euo pipefail\n' + CONFIG + harness + REPORT
        result = subprocess.run(['bash', '-s', '--', '--tests', 'generic/009', '--output', str(output)],
                                env=env, cwd=workspace, input=launcher.encode(),
                                capture_output=True, timeout=10)
        assert result.returncode == want_rc, result
        assert b'ERROR: could not write primary validation JSON:' in result.stderr, result
        assert b'Validation copied to:' not in result.stdout and b'VALIDATION: PASS' not in result.stdout, result
        assert list(output.parent.iterdir()) == [output], result
        assert list(output.iterdir()) == [previous] and previous.read_bytes() == b'previous report', result
        report = json.loads((workspace / 'validation.json').read_bytes())
        assert set(report['rows'][0]['outcome']) == {want_outcome}, report


def check_publication(row, outcome, rc, *, obstruction=None, diagnostic=None):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        report_dir = workspace / 'publish'
        output = report_dir / 'validation.json'
        serial = workspace / 'qemu-boot.log'
        serial.write_text('kernel_version=fixture\n' + ACTIVE + row + DONE)
        artifacts = ('qemu-guest-memory.elf', 'crash.cmds', 'qmp-dump-0.log')
        for name in artifacts:
            (workspace / name).write_bytes(name.encode() + b'\0')
        (workspace / artifacts[0]).chmod(0o600)
        # Admit a valid primary path, then simulate a report destination
        # that collided while the guest was running.
        harness = r'''
RUN_DIR=$PWD
VAL_LOG=$PWD/qemu-boot.log
CRASHDUMP_FILE=$PWD/qemu-guest-memory.elf
CRASH_ANALYSIS=$PWD/crash-analysis.txt
CRASH_CMDS=$PWD/crash.cmds
QEMU_RC=0
QEMU_TIMED_OUT=0
HAS_KVM=0
case "$OBSTRUCTION" in
  '') ;;
  parent) printf '%s' 'keep parent' > publish ;;
  *) mkdir -p "publish/$OBSTRUCTION"
     printf '%s' 'keep nested file' > "publish/$OBSTRUCTION/$OBSTRUCTION" ;;
esac
'''
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        env.update(LC_ALL='C', OBSTRUCTION=obstruction or '')
        env[PREFIX + 'CRASHDUMP'] = '1'
        launcher = 'set -euo pipefail\n' + CONFIG + harness + REPORT
        result = subprocess.run(['bash', '-s', '--', '--tests', 'generic/009', '--output', str(output)],
                                env=env, cwd=workspace, input=launcher.encode(),
                                capture_output=True, timeout=10)
        assert result.returncode == rc, (obstruction, result)
        report = json.loads((workspace / 'validation.json').read_bytes())
        assert set(report['rows'][0]['outcome']) == {outcome}, (obstruction, report)
        if obstruction:
            path = report_dir if obstruction == 'parent' else report_dir / obstruction
            assert f'ERROR: could not {diagnostic}: {path}'.encode() in result.stderr, (obstruction, result)
            assert b'VALIDATION: PASS' not in result.stdout, (obstruction, result)
            assert b'Validation copied to:' not in result.stdout, (obstruction, result)
            if obstruction == 'parent':
                assert report_dir.read_bytes() == b'keep parent'
                return
            assert list(path.iterdir()) == [path / obstruction], (obstruction, result)
            assert (path / obstruction).read_bytes() == b'keep nested file', obstruction
            manifest = report_dir / 'validation-manifest.json'
            assert not manifest.is_file(), (obstruction, result)
        else:
            assert b'VALIDATION: PASS' in result.stdout and not result.stderr, result
            assert json.loads(output.read_text()) == report
            manifest = json.loads((report_dir / 'validation-manifest.json').read_text())
            assert manifest['verdict'] == 'go' and Path(manifest['log']).read_bytes() == serial.read_bytes()
            for name in artifacts:
                assert (report_dir / name).read_bytes() == (workspace / name).read_bytes(), name
            assert (report_dir / artifacts[0]).stat().st_mode & 0o777 == 0o600
            assert not (report_dir / 'crash-analysis.txt').exists()


def check_invalid_setting(setting, value):
    with tempfile.TemporaryDirectory() as work:
        settings = Path(work) / 'passed-preflight'
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        env.update(LC_ALL='C', SETTINGS_FILE=str(settings))
        env[PREFIX + setting] = value
        launcher = 'set -euo pipefail\n' + CONFIG + CAPTURE_SETTINGS
        result = subprocess.run(['bash', '-s'], env=env, input=launcher.encode(),
                                cwd=work, capture_output=True, timeout=10)
        assert result.returncode == 2, (setting, value, result)
        assert (PREFIX + setting).encode() in result.stderr, (setting, value, result)
        assert not settings.exists(), (setting, value, result)


check_invalid_setting('PER_TEST_TIMEOUT', '05x')
check_invalid_setting('QEMU_MEMORY_MB', '000')
check_invalid_setting('STORE_IMAGE_MB', '09223372036854775808')


def check_invalid_timeout(operand, diagnostic):
    with tempfile.TemporaryDirectory() as work:
        workspace = Path(work).resolve()
        report = workspace / 'validation.json'
        report.write_bytes(b'previous report')
        settings = workspace / 'passed-preflight'
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        env.update(LC_ALL='C', SETTINGS_FILE=str(settings))
        args = ['--output', str(report), '--timeout', *operand]
        launcher = 'set -euo pipefail\n' + CONFIG + CAPTURE_SETTINGS
        result = subprocess.run(['bash', '-s', '--', *args], env=env,
                                cwd=workspace, input=launcher.encode(), capture_output=True, timeout=10)
        assert (result.returncode, result.stdout, result.stderr) == (2, b'', diagnostic), (operand, result)
        assert list(workspace.iterdir()) == [report] and report.read_bytes() == b'previous report', operand


check_invalid_timeout([], b'ERROR: --timeout requires a number of seconds\n')
check_invalid_timeout([''], b'invalid --timeout/TIDEFS_FUSE_XFSTESTS_TIMEOUT: \n')
check_invalid_timeout(['--keep-tmp'], b'invalid --timeout/TIDEFS_FUSE_XFSTESTS_TIMEOUT: --keep-tmp\n')


def check_overflow(per_test, tests, offending):
    with tempfile.TemporaryDirectory() as work:
        settings = Path(work) / 'passed-preflight'
        env = {key: value for key, value in os.environ.items() if not key.startswith(PREFIX)}
        env.update(LC_ALL='C', SETTINGS_FILE=str(settings))
        env[PREFIX + 'PER_TEST_TIMEOUT'] = str(per_test)
        result = subprocess.run(['bash', '-s', '--', '--tests', tests], env=env,
                                input=('set -euo pipefail\n' + CONFIG + CAPTURE_SETTINGS).encode(),
                                cwd=work, capture_output=True, timeout=10)
        assert result.returncode == 2, result
        assert f'automatic QEMU timeout exceeds shell integer range at {offending}'.encode() in result.stderr, result
        assert not settings.exists(), result


def check_elapsed(now, budget, expired):
    script = f'set -euo pipefail\ndate() {{ echo 1000; }}\n{START_CLOCK}\nnow={now}\nTIMEOUT_SEC={budget}\n'
    script += TIMEOUT_CHECK + '\n  exit 17\nfi\n'
    result = subprocess.run(['bash', '-s'], input=script, text=True, capture_output=True, timeout=10)
    assert result.returncode == (17 if expired else 0), (now, budget, result)


check_overflow(SHELL_MAX - 629, 'generic/009', 'generic/009')
check_overflow(SHELL_MAX - 630, 'generic/009 generic/010', 'generic/010')
for now, expired in ((999, False), (1000, False), (1029, False), (1030, True), (1031, True)):
    check_elapsed(now, 30, expired)
check_elapsed(1000, SHELL_MAX, False)
check_elapsed(SHELL_MAX, SHELL_MAX, False)

for name in ('qemu-boot.log', 'SUMMARY.md', 'validation-manifest.json',
             'qemu-guest-memory.elf', 'crash-analysis.txt', 'crash.cmds',
             'qmp-dump-timeout.log', 'QEMU-BOOT.LOG', 'QmP-Dump-Post-Exit.LOG'):
    check_reserved_output(name)
check_reserved_output('qmp-dump-timeout.log', crashdump=True, existing=True)
check_reserved_output('validation-manifest.json', existing=True)

for path in (None, '', 'publish/validation.json', 'publish/validation.json/', 'missing/'):
    check_invalid_output_path(path)
check_output_becomes_directory(PASS, 2, 'pass')
check_output_becomes_directory(FAIL, 1, 'fail')

check_publication(PASS, 'pass', 0)
for target, error in (
        ('parent', 'create validation output directory'),
        ('qemu-boot.log', 'write validation boot log'),
        ('qemu-guest-memory.elf', 'write validation crash artifact'),
        ('qmp-dump-0.log', 'write validation crash artifact'),
        ('SUMMARY.md', 'write validation summary'),
        ('validation-manifest.json', 'write validation manifest')):
    check_publication(PASS, 'pass', 2, obstruction=target, diagnostic=error)
    check_publication(FAIL, 'fail', 1, obstruction=target, diagnostic=error)

check('clean completion', ACTIVE + PASS + DONE, 0, False, 0, {ROW: 'pass'})
check('replace an existing report', ACTIVE + PASS + DONE, 0, False, 0, {ROW: 'pass'},
      existing_output=True)
check('nearby output name', ACTIVE + PASS + DONE, 0, False, 0, {ROW: 'pass'},
      output_name='qemu-boot.log.json')
check('clean skip', ACTIVE + SKIP + DONE, 0, False, 0, {ROW: 'skip'})
check('explicit shell-limit timeout suppresses automatic expansion', ACTIVE + PASS + DONE,
      0, False, 0, {ROW: 'pass'}, launch_overrides={'PER_TEST_TIMEOUT': str(SHELL_MAX)},
      explicit_timeout=str(SHELL_MAX), effective_timeout=SHELL_MAX)
check('automatic timeout exactly at shell limit', ACTIVE + PASS + DONE,
      0, False, 0, {ROW: 'pass'}, launch_overrides={'PER_TEST_TIMEOUT': str(SHELL_MAX - 630)},
      auto_timeout=True, effective_timeout=SHELL_MAX)
check('auto-expanded timeout', ACTIVE + PASS + 'TIDEFS-ROW PASS: xfstests_generic/013\n' + DONE,
      0, False, 0, {ROW: 'pass', 'xfstests_generic/013': 'pass'}, auto_timeout=True,
      requested='generic/009 generic/013')
padded = dict(TIMEOUT='0005', PER_TEST_TIMEOUT='000113', GENERIC_013_TIMEOUT='0701',
              QEMU_MEMORY_MB='0512', STORE_IMAGE_MB='0128')
check('padded explicit timeout and guest geometry', ACTIVE + PASS + DONE,
      0, False, 0, {ROW: 'pass'}, launch_overrides=padded,
      explicit_timeout='0300', effective_timeout=300)
check('decimal auto-expansion with padded row budgets',
      ACTIVE + PASS + 'TIDEFS-ROW PASS: xfstests_generic/013\n' + DONE,
      0, False, 0, {ROW: 'pass', 'xfstests_generic/013': 'pass'},
      launch_overrides=padded, auto_timeout=True, requested='generic/009 generic/013')

check('failed VM after verified row', ACTIVE + PASS + DONE, 23, False, 2, {ROW: 'pass', 'qemu_exit': 'blocked'})
check('timeout after verified row despite zero exit', ACTIVE + PASS + DONE, 0, True, 2,
      {ROW: 'pass', 'qemu_timeout': 'blocked'})
check('timeout before any row started', '', 143, True, 2,
      {ROW: 'blocked', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'})
check('timeout during unfinished row', ACTIVE, 143, True, 1,
      {ROW: 'fail', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'})
no_row_timeout = {ROW: 'blocked', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'}
check('start text inside a diagnostic is not evidence', 'test said: ' + ACTIVE, 143, True, 2,
      no_row_timeout)
check('start text with trailing words is not evidence', ACTIVE.rstrip() + ' warning\n', 143, True, 2,
      no_row_timeout)
check('unrequested start alone is not evidence', '=== Running generic/013 ===\n', 143, True, 2,
      no_row_timeout)
check('serial CRLF and unrequested start preserve latest requested start',
      ACTIVE.replace('\n', '\r\n') + '=== Running generic/013 ===\n', 143, True, 1,
      {ROW: 'fail', 'harness_no_validation_rows': 'blocked', 'qemu_timeout': 'blocked'})
check('timeout after latest requested verdict does not blame earlier row',
      ACTIVE + '=== Running generic/013 ===\nTIDEFS-ROW PASS: xfstests_generic/013\n',
      143, True, 2, {ROW: 'blocked', 'xfstests_generic/013': 'pass', 'qemu_timeout': 'blocked'},
      requested='generic/009 generic/013')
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
print('FUSE host report: row outcomes, guest completion, decimal settings, timeout limits, report publication, rerun settings, and diagnostic bytes checked')
