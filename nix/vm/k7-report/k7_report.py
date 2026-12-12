# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""K7 row accounting. Counting a live progress report does not seal it."""
import argparse
from collections import Counter
import json
from pathlib import Path
import shutil

FIELDS = {'pass': 'passed', 'skip': 'skipped', 'unsupported': 'unsupported',
          'deferred': 'deferred', 'environment-refusal': 'environment_refusals',
          'product-fail': 'product_failures', 'harness-fail': 'harness_failures'}


def count_rows(report):
    requested = set(report['requested_tests'])
    counts = Counter((r['name'] in requested, r['status']) for r in report['results'])
    for selected, prefix, total in [(True, '', 'requested_result_count'),
                                    (False, 'infrastructure_', 'infrastructure_result_count')]:
        for status, field in FIELDS.items():
            report[prefix + field] = counts[selected, status]
        report[total] = sum(counts[selected, status] for status in FIELDS)
    report['failed'] = report['product_failures'] + report['harness_failures']


def failure(name, kind, reason):
    return dict(name=name, status='harness-fail', tier='QemuGuest', failure_class=kind, output=reason)


def finish_file(path, expected, vm_rc=None, host_signal=None, launcher_signal=None, runner_rc=None):
    """After the producer exits, account for the host's selection, not guest totals."""
    try:
        report = json.loads(path.read_bytes())
        if not isinstance(report, dict) or report.get('requested_tests') != expected:
            raise ValueError('guest selection differs from the host request')
        rows = report.get('results')
        if not isinstance(rows, list) or not all(isinstance(r, dict) and isinstance(r.get('name'), str)
                and r['name'] and isinstance(r.get('status'), str) and r['status'] in FIELDS for r in rows):
            raise ValueError('invalid result name or status')
    except FileNotFoundError:
        if not (host_signal or launcher_signal):
            raise
        report = dict(test='tidefs-k7-vfs-xfstests-validation', version=4,
                      harness='nixos-vm-outside-nix-sandbox-upstream-xfstests', scope='kernel-vfs-pinned-linux',
                      execution_boundary='qemu-launched-outside-nix-build-sandbox', local_host_kernel_used=False,
                      requested_tests=expected, results=[])
    except (ValueError, UnicodeError) as err:
        # Do not destroy the diagnostic or copy any counters from an invalid report.
        shutil.copyfile(path, str(path) + '.invalid')
        report = dict(test='tidefs-k7-vfs-xfstests-validation', version=4,
                      requested_tests=expected, results=[failure(n, 'InvalidGuestValidation', str(err)) for n in expected])
    rows = report['results']
    seen = Counter(r['name'] for r in rows)
    missing = [n for n in expected if not seen[n]]
    duplicates = {n for n in expected if seen[n] > 1}
    if duplicates:
        # A requested row has one verdict. Infrastructure events may repeat;
        # neither their counts nor unambiguous sibling rows need correction.
        shutil.copyfile(path, str(path) + '.invalid')
        rows[:] = [r for r in rows if r['name'] not in duplicates]
        rows.extend(failure(n, 'DuplicateRequestedRow', f'guest recorded {seen[n]} verdicts for {n}')
                    for n in expected if n in duplicates)
    kind = 'MissingRequestedRow'
    reason = 'guest report ended before classifying this requested row'
    if host_signal or launcher_signal:
        kind, marker, source = (('HostRunnerInterrupted', 'host_wrapper_interrupted', 'host wrapper') if host_signal else
                                ('QemuLauncherInterrupted', 'qemu_launcher_interrupted', 'QEMU launcher'))
        reason = f'{source} interrupted ({host_signal or launcher_signal}) before publishing final validation'
        rows.append(failure(marker, kind, reason))
    elif missing and vm_rc is not None:
        timeout = vm_rc in (124, 137)
        kind = 'QemuGuestTimeout' if timeout else 'QemuGuestExitAfterPartialValidation'
        reason += f'; QEMU rc={vm_rc}'
        active = report.get('active_xfstest')
        if active:
            reason += f"; active_xfstest={active} active_stage={report.get('active_xfstest_stage', 'unknown')}"
        marker = 'qemu_guest_timeout_after_partial_validation' if timeout else 'qemu_guest_exit_after_partial_validation'
        rows.append(failure(marker, kind, reason))
    elif vm_rc:
        rows.append(failure('qemu_guest_exit', 'QemuGuestExit', f'QEMU exited with rc={vm_rc} after reporting rows'))
    if runner_rc:
        rows.append(failure('vm_runner_exit', 'VmRunnerExit', f'VM launcher exited with rc={runner_rc}'))
    for name in missing:
        active_timeout = vm_rc in (124, 137) and report.get('active_xfstest') == name
        rows.append(failure(name, 'QemuGuestTimeoutDuringActiveXfstest' if active_timeout else kind, reason))
    count_rows(report)
    tmp = path.with_suffix('.json.tmp')
    tmp.write_text(json.dumps(report, indent=2, sort_keys=True) + '\n', encoding='utf-8')
    tmp.replace(path)


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=finish_file.__doc__)
    cli.add_argument('selection', type=Path)
    cli.add_argument('report', type=Path)
    outcome = cli.add_mutually_exclusive_group()
    outcome.add_argument('vm_rc', nargs='?', type=int)
    outcome.add_argument('--runner-exit', type=int)
    for source in ('host', 'launcher'):
        outcome.add_argument('--' + source + '-signal', choices=['HUP', 'INT', 'TERM'])
    args = cli.parse_args()
    finish_file(args.report, json.loads(args.selection.read_bytes()), args.vm_rc, args.host_signal,
                args.launcher_signal, args.runner_exit)
