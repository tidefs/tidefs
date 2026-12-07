# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the K7 CLI's report selection and publication without a Nix build or VM."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import textwrap

root = Path(__file__).resolve().parents[2]
source = (root/'nix/vm/k7-vfs-xfstests-validation.nix').read_text()
shell = source.split('writeShellScriptBin "tidefs-k7-vfs-xfstests-validation" \'\'\n', 1)[1].rsplit("\n  '';", 1)[0]
# Substitute only the artifact realization step. Selection, runner invocation,
# aggregation, cleanup, exit status, and both publication paths are the CLI's.
shell = shell[:shell.index('    REPO_SOURCE_ROOT="$REPO_ROOT"')] + '''
    build_vm_runner() {
      if [ "${INTERRUPT_BEFORE:-}" = "$(jq -r '.[0]' "$1")" ]; then kill -TERM "$$"; fi
      echo "$FIXTURE"
    }
''' + shell[shell.index('    run_vm_runner() {'):]
shell = re.sub(r'^    AUTO_KO_PATH=.*$', '    AUTO_KO_PATH=""', shell, flags=re.M)
shell = re.sub(r'\$\{pkgs\.(?:coreutils|jq|git|python3|gnused)\}/bin/', '', shell).replace("''${", '${')
shell = shell.replace('${./k7-report}', str(root/'nix/vm/k7-report'))
assert '${pkgs.' not in shell

with tempfile.TemporaryDirectory() as work:
    tmp = Path(work); dest = tmp/'published'; dest.mkdir()
    runroot = tmp/'workspace'; fixture = tmp/'fixture'; (fixture/'bin').mkdir(parents=True)
    exe = fixture/'bin/tidefs-k7-vfs-xfstests-vm-runner'
    exe.write_text('''#!/bin/sh
set -eu
[ "$1" = --shared-dir ]
printf '%s\\n' "$2" >> "$LAUNCHES"
if [ "$GUEST" != no-report ]; then
    mkdir -p "$2/tidefs-validation"
    cp "$PASS_REPORT" "$2/tidefs-validation/validation.json"
    if [ "$GUEST" = cannot-seal ]; then mkdir "$2/tidefs-validation/validation.json.tmp"; fi
fi
if [ "${INTERRUPT_AFTER_PROGRESS:-0}" = 1 ]; then kill -TERM "$PPID"; fi
exit "$LAUNCH_RC"
'''); exe.chmod(0o700)
    cli = tmp/'cli'; cli.write_text(shell)
    row = 'generic/009'
    good = json.dumps(dict(requested_tests=[row], results=[dict(name=row,status='pass')], passed=1))
    passed = tmp/'pass.json'; passed.write_text(good)
    # Left by a previous CLI with --keep-tmp or an interrupted run.
    old = dest/'vm-shared'/'tidefs-validation'; old.mkdir(parents=True)
    stored = old/'validation.json'; stored.write_text(good)
    log = tmp/'launches'; output = dest/'validation.json'
    env = dict(PATH=os.environ['PATH'], HOME=str(tmp), PYTHONDONTWRITEBYTECODE='1', LC_ALL='C',
               TIDEFS_REPO_ROOT=str(tmp), TIDEFS_K7_TFS_XFSTESTS_TMPDIR=str(runroot),
               FIXTURE=str(fixture), PASS_REPORT=str(passed), LAUNCHES=str(log))
    for isolated in (False, True):
        for guest, rc in [('pass',0), ('no-report',0), ('no-report',23)]:
            args = ['bash',str(cli),'--tests',row,'--output',str(output)]
            if isolated: args.append('--isolate-rows')
            if guest == 'pass': args.append('--keep-tmp')
            p = subprocess.run(args, cwd=tmp, env=dict(env,GUEST=guest,LAUNCH_RC=str(rc)),
                               capture_output=True, text=True, timeout=30)
            status = 'pass' if guest=='pass' else 'harness-fail'
            report = json.loads(output.read_text())
            rows = [r for r in report['results'] if r['name']==row]
            assert (p.returncode, [r['status'] for r in rows]) == (int(guest!='pass'),[status]), (guest, rc, p.returncode, rows, p.stderr)
            if guest!='pass': assert report['harness_failures']==1 and report['passed']==0
    shares = [Path(s) for s in log.read_text().splitlines()]
    assert len(shares)==len(set(shares))==6 and all(runroot in s.parents for s in shares)
    assert [s.is_dir() for s in shares] == [True,False,False]*2
    assert stored.read_text()==good
    def run_report(selection, payload, expected_rc, *, isolated=False):
        passed.write_text(payload if isinstance(payload, str) else json.dumps(payload))
        args = ['bash', str(cli), '--tests', ' '.join(selection), '--output', str(output)]
        if isolated: args.append('--isolate-rows')
        proc = subprocess.run(args, cwd=tmp, env=dict(env,GUEST='pass',LAUNCH_RC='0'),
                              capture_output=True, text=True, timeout=30)
        assert proc.returncode == expected_rc, (proc.returncode, proc.stderr, output.read_text())
        return json.loads(output.read_text())

    absent = 'generic/008'
    pair = [row, absent]
    partial = dict(requested_tests=pair, results=[dict(name=row, status='pass')], passed=1, harness_failures=0)
    report = run_report(pair, partial, 1)
    assert [(r['name'],r['status']) for r in report['results']] == [(row,'pass'),(absent,'harness-fail')]
    assert (report['passed'],report['harness_failures'],report['requested_result_count']) == (1,1,2)
    for payload in [dict(partial, requested_tests=[row]), '{', dict(partial, results=[dict(name=row,status='pending')])]:
        report = run_report(pair, payload, 1)
        assert [(r['name'],r['failure_class']) for r in report['results']] == [(r,'InvalidGuestValidation') for r in pair]
        assert (dest/'validation.json.invalid').read_bytes() == passed.read_bytes()
    classified = [dict(name=row,status='product-fail'), dict(name=absent,status='skip')]
    report = run_report(pair, dict(partial, passed=2, product_failures=0, results=classified), 1)
    assert (report['passed'],report['skipped'],report['product_failures']) == (0,1,1)
    # A requested row has one verdict, not a bag of attempts. Do not elect the
    # first or last result, even if they agree. Unrelated observations survive.
    for duplicate in ('pass', 'product-fail'):
        steps = [dict(name='probe', status='pass')] * 2
        rows = [dict(name=row, status='pass'), *steps, dict(name=absent, status='skip'),
                dict(name=row, status=duplicate)]
        report = run_report(pair, dict(requested_tests=pair, results=rows), 1)
        assert sorted((r['name'],r['status']) for r in report['results'] if r['name'] in pair) == sorted([(row,'harness-fail'),(absent,'skip')])
        assert (report['requested_result_count'],report['passed'],report['product_failures'],
                report['harness_failures'],report['skipped'],report['infrastructure_passed']) == (2,0,0,1,1,2)
        assert next(r for r in report['results'] if r['name']==row)['failure_class'] == 'DuplicateRequestedRow'
        assert (dest/'validation.json.invalid').read_bytes() == passed.read_bytes()
    doubled = [dict(name=row, status='pass')] * 2
    report = run_report([row], dict(requested_tests=[row], results=doubled), 1, isolated=True)
    assert (report['requested_result_count'], report['harness_failures'], report['passed']) == (1,1,0)
    assert (dest/report['artifacts']['rows'][row]/'validation.json.invalid').read_bytes() == passed.read_bytes()
    # Both isolated VMs return the same fixture. Only the one assigned `row`
    # can certify it; its extra result for `absent` is not that VM's row.
    both = [dict(name=r,status='pass') for r in pair]
    report = run_report(pair, dict(requested_tests=[row],results=both), 1, isolated=True)
    assert [(r['name'],r['status']) for r in report['results'] if r['name'] in pair] == [(row,'pass'),(absent,'harness-fail')]
    assert report['infrastructure_passed'] == 1 and report['passed'] == 1
    requested = ['generic/007','generic/008','xfs/001','xfs/002','tidefs/keep-size']
    outcomes = [dict(name=r,status='skip') for r in requested]
    report = run_report(['generic/007-008','xfs/001-xfs/002',requested[-1]],
                        dict(requested_tests=requested,results=outcomes), 0)
    assert report['requested_tests'] == requested and report['skipped'] == len(requested)
    before = log.read_text()
    published = output.read_bytes()
    run_report([row, row], {}, 2, isolated=True)
    # A guest may record a successful boot and then exit without running a
    # row. That observation can never be selected as the test itself.
    boot = dict(name='qemu_boot', status='pass', tier='QemuGuest')
    run_report(['qemu_boot'], dict(requested_tests=['qemu_boot'],results=[boot]), 2)
    for rejected in (['host_wrapper_interrupted'], ['generic/001-xfs/002'], ['generic/009-008'],
                     ['tidefs/a_123','tidefs_a/123'], [row,'generic/../009']):
        run_report(rejected, {}, 2, isolated=True)
    assert log.read_text() == before and output.read_bytes() == published

    # Exercise the historical extent command with only VM execution substituted.
    source = (root/'nix/vm/kernel-truncate-fallocate-validation.nix').read_text()
    extent_shell = source.split('writeShellScriptBin "tidefs-kmod-extent-validation" \'\'\n',1)[1].rsplit("\n''",1)[0]
    extent = tmp/'extent'
    extent.write_text(extent_shell.replace('${k7VfsXfstestsValidation}/bin/tidefs-k7-vfs-xfstests-validation',
                                            'bash "$K7_CLI"').replace("''${", '${'))
    probes = ['tidefs/truncate-regrow', 'tidefs/punch-zero', 'tidefs/reserve-holes']
    ok = [dict(name=n,status='pass') for n in probes]
    for rows, guest_mode, launcher_rc, want in [
            (ok,'pass',0,0), (ok,'no-report',0,1), (ok[:-1],'pass',0,1),
            ([*ok[:-1],dict(ok[-1],status='skip')],'pass',0,1),
            ([*ok[:-1],dict(ok[-1],status='deferred')],'pass',0,1),
            ([*ok[:-1],dict(ok[-1],status='product-fail')],'pass',0,1),
            ([*ok,dict(name='cleanup',status='harness-fail')],'pass',0,1), (ok,'pass',23,1)]:
        passed.write_text(json.dumps(dict(requested_tests=probes,results=rows,passed=3)))
        proc = subprocess.run(['bash',str(extent),'--output',str(output)], cwd=tmp,
                              env=dict(env,K7_CLI=str(cli),GUEST=guest_mode,LAUNCH_RC=str(launcher_rc)),
                              capture_output=True, text=True, timeout=30)
        report = json.loads(output.read_bytes())
        assert (proc.returncode,report['requested_tests']) == (want,probes), (proc.stderr,report)
        if launcher_rc:
            assert report['passed']==3 and report['infrastructure_harness_failures']==1, report

    # Interrupt the real host wrapper after a serial progress write or while
    # realizing the second isolated VM (after the first row was sealed).
    for label, isolated, payload, flags, launches, completed in [
        ('between-vms', True, good, {'INTERRUPT_BEFORE': absent}, 1, [row]),
        ('serial-progress', False, json.dumps(partial), {'INTERRUPT_AFTER_PROGRESS': '1'}, 1, [row]),
        ('before-first-vm', False, good, {'INTERRUPT_BEFORE': row}, 0, []),
    ]:
        publication = tmp/label; publication.mkdir()
        out = publication/'requested-output.json'
        out.write_text(good)  # A previous invocation must not mask this interruption.
        passed.write_text(payload)
        args = ['bash', str(cli), '--tests', ' '.join(pair), '--output', str(out)]
        if isolated: args.append('--isolate-rows')
        started = log.read_text().splitlines()
        proc = subprocess.run(args, cwd=tmp, env=dict(env,GUEST='pass',LAUNCH_RC='0',**flags),
                              capture_output=True, text=True, timeout=30)
        assert proc.returncode == 143 and len(log.read_text().splitlines()) == len(started)+launches, proc.stderr
        interrupted = json.loads(out.read_bytes())
        assert out.read_bytes() == (publication/'validation.json').read_bytes()
        assert interrupted['requested_result_count'] == 2, interrupted
        assert (interrupted['passed'], interrupted['harness_failures'], interrupted['infrastructure_harness_failures']) == (len(completed),2-len(completed),1)
        selected = {r['name']: r for r in interrupted['results']}
        for name in pair:
            if name in completed: assert selected[name]['status'] == 'pass'
            else: assert selected[name]['failure_class'] == 'HostRunnerInterrupted'
        assert selected['host_wrapper_interrupted']['failure_class'] == 'HostRunnerInterrupted'
        if isolated: assert set(interrupted['artifacts']['rows']) == {row}

    # A finalizer I/O failure is not permission for EXIT cleanup to publish
    # raw guest progress. Keep that invocation's evidence for diagnosis.
    failed_out = tmp/'cannot-seal'/'validation.json'
    passed.write_text(json.dumps(partial))
    proc = subprocess.run(['bash', str(cli), '--tests', ' '.join(pair), '--output', str(failed_out)],
                          cwd=tmp, env=dict(env,GUEST='cannot-seal',LAUNCH_RC='0'),
                          capture_output=True, text=True, timeout=30)
    share = Path(log.read_text().splitlines()[-1])
    assert proc.returncode != 0 and not failed_out.exists()
    assert (share/'tidefs-validation'/'validation.json').read_bytes() == passed.read_bytes()

    # Exercise the actual progress writer, then the post-wait branch (no QEMU).
    vm = (root/'nix/vm/k7-vfs-xfstests-nixos-test.nix').read_text()
    # Invoke the standalone launcher's real argument checks. Stop before it
    # creates any working directory or starts QEMU, even in the good control.
    prefix = vm.split('writeShellScriptBin "tidefs-k7-vfs-xfstests-vm-runner"',1)[1].split('set -euo pipefail',1)[1]
    prefix = prefix[:prefix.index('  shared_dir="$(')].replace('${reportTools}',str(root/'nix/vm/k7-report'))
    prefix = prefix.replace('${pkgs.python3}/bin/python3','python3').replace('${testsJson}','"$selection"')
    selected_file = tmp/'standalone-selection.json'; unused_share = tmp/'unused-share'
    for selection_value, expected_rc in [(requested,0), (['qemu_boot'],2), ([row,row],2)]:
        selected_file.write_text(json.dumps(selection_value))
        proc = subprocess.run(['bash','-eu','-c',prefix+'echo ready','launcher','--shared-dir',str(unused_share)],
                              cwd=tmp, env=dict(env,selection=str(selected_file)), capture_output=True, text=True, timeout=30)
        assert (proc.returncode, proc.stdout.strip()) == (expected_rc, 'ready' if expected_rc==0 else ''), proc.stderr
        assert not unused_share.exists()
    writer = vm[vm.index('    validation = {'):vm.index('    def run(args,')]
    writer += vm[vm.index('    def record(name,'):vm.index('    def already_recorded(')]
    writer = textwrap.dedent(writer).replace('${reportTools}', str(root/'nix/vm/k7-report'))
    guest_share = tmp/'qemu-share'; ad = guest_share/'tidefs-validation'; ad.mkdir(parents=True)
    readback = ad/'validation.json'; selection = tmp/'selection.json'; selection.write_text(json.dumps(pair))
    guest = dict(os=os, json=json, sys=sys, requested_tests=pair, per_test_timeout=5,
                 overall_timeout=10, disk_size_mb=1, artifact_dir=str(ad))
    exec(writer, guest)
    guest['record'](row, 'pass', 'first row complete')
    guest['validation']['active_xfstest'] = absent
    guest['write_validation_json']()
    progress = readback.read_bytes()
    assert json.loads(progress)['requested_result_count'] == 1
    # Send HUP to a fixture shell executing the standalone launcher's real
    # trap. No QEMU is running. It must seal serial progress even without the CLI.
    interrupt = vm[vm.index('  QEMU_RUNNER_PID=""'):vm.index('  set +e', vm.index('  interrupt_qemu_runner() {'))]
    interrupt = re.sub(r'\$\{pkgs\.(?:coreutils|jq|python3)\}/bin/', '', interrupt)
    interrupt = interrupt.replace('${testsJson}', '"$selection"').replace('${reportTools}', str(root/'nix/vm/k7-report'))
    interrupt = interrupt.replace('${builtins.toJSON requestedTests}', json.dumps(pair))
    proc = subprocess.run(['bash','-eu','-c',interrupt+'\nkill -HUP "$$"'], capture_output=True, timeout=30,
                          env=dict(env,shared_dir=str(guest_share),selection=str(selection)))
    stopped = json.loads(readback.read_bytes()); assert proc.returncode == 129, proc.stderr
    assert (stopped['passed'],stopped['harness_failures'],stopped['infrastructure_harness_failures']) == (1,1,1)
    assert next(r for r in stopped['results'] if r['name']==absent)['failure_class'] == 'QemuLauncherInterrupted'
    finish = vm[vm.index('  if [ "$vm_rc" -ne 0 ] && [ ! -f'):vm.rindex("\n''")]
    finish = re.sub(r'\$\{pkgs\.(?:coreutils|jq|python3)\}/bin/', '', finish)
    finish = finish.replace('${testsJson}', '"$selection"').replace('${reportTools}', str(root/'nix/vm/k7-report'))
    finish = finish.replace('${builtins.toJSON requestedTests}', json.dumps(pair))
    for rc, why in [(0,'QemuGuestExitAfterPartialValidation'), (124,'QemuGuestTimeoutDuringActiveXfstest')]:
        readback.write_bytes(progress)
        subprocess.run(['bash','-eu','-c',finish], check=True, capture_output=True, timeout=30,
                       env=dict(env,shared_dir=str(guest_share),vm_rc=str(rc),selection=str(selection)))
        report = json.loads(readback.read_bytes())
        assert (report['passed'],report['harness_failures'],report['infrastructure_harness_failures']) == (1,1,1)
        assert next(r for r in report['results'] if r['name']==absent)['failure_class'] == why
    # Even after both row results arrive, a QEMU timeout is not a clean run.
    readback.write_text(json.dumps(dict(requested_tests=pair,results=both)))
    subprocess.run(['bash','-eu','-c',finish], check=True, capture_output=True, timeout=30,
                   env=dict(env,shared_dir=str(guest_share),vm_rc='124',selection=str(selection)))
    report = json.loads(readback.read_bytes())
    assert (report['passed'],report['harness_failures'],report['infrastructure_harness_failures']) == (2,0,1)
print('K7 reporting: serial, isolated and interrupted runs account for the selection; unsealed progress stays in the workspace')
