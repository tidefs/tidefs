{
  system,
  repoRoot,
  modulePath,
  testsJson,
  timeoutSec,
  perTestTimeoutSec,
  diskSizeMb,
}:

let
  flake = builtins.getFlake ("path:" + repoRoot);
  pkgs = import flake.inputs.nixpkgs {
    inherit system;
    overlays = [ (import flake.inputs."rust-overlay") ];
  };
  linuxKernelStable = flake.packages.${system}.linuxKernelStable;
  tidefsPackage = flake.packages.${system}.tidefsCtlRuntime;
  xfstests = flake.packages.${system}.xfstests;
  requestedTests = builtins.fromJSON (builtins.readFile testsJson);
  effectiveModulePath = modulePath;
  # This template is imported as a single Nix store file, without siblings.
  reportTools = "${flake.outPath}/nix/vm/k7-report";
  # These serials belong only to the two empty images created in the private run directory.
  testSerial = "tidefs-k7-test";
  scratchSerial = "tidefs-k7-scratch";
  diskTool = pkgs.writeShellScript "k7-xfstests-disks" ''
    exec ${pkgs.python3}/bin/python3 ${flake.outPath}/proofs/xfstests/k7_disks.py ${toString diskSizeMb} ${testSerial} ${scratchSerial} "$@"
  '';
  rangeProbe = name: source: if builtins.elem "tidefs/${name}" requestedTests then
    pkgs.runCommandCC "tidefs-${name}" {} ''
      $CC -std=c11 -O2 -Wall -Wextra -Werror ${flake.outPath}/proofs/xfstests/${source} -o "$out"
    '' else "";

  guestHarness = pkgs.writeText "tidefs-k7-vfs-xfstests-guest.py" ''
    import json
    import os
    import re
    import shlex
    import signal
    import shutil
    import subprocess
    import sys
    import tempfile
    import textwrap
    import time

    requested_tests = ${builtins.toJSON requestedTests}
    per_test_timeout = ${toString perTestTimeoutSec}
    overall_timeout = ${toString timeoutSec}
    disk_size_mb = ${toString diskSizeMb}
    step_timeout = max(30, min(120, per_test_timeout))
    mount_probe_timeout = max(10, min(30, step_timeout))
    shared_dir = os.environ.get("TIDEFS_SHARED_DIR", "/tmp/shared")
    artifact_dir = os.path.join(shared_dir, "tidefs-validation")
    os.makedirs(artifact_dir, exist_ok=True)

    validation = {
        "test": "tidefs-k7-vfs-xfstests-validation",
        "version": 4,
        "harness": "nixos-vm-outside-nix-sandbox-upstream-xfstests",
        "scope": "kernel-vfs-pinned-linux",
        "requested_tests": requested_tests,
        "per_test_timeout_secs": per_test_timeout,
        "overall_timeout_secs": overall_timeout,
        "disk_size_mb": disk_size_mb,
        "execution_boundary": "qemu-launched-outside-nix-build-sandbox",
        "local_host_kernel_used": False,
        "results": [],
        "artifacts": {
            "dmesg": "dmesg.log", "journal": "journal.log",
            "qemu": "qemu.log", "qemu_wrapper": "qemu-wrapper.log",
        },
    }

    sys.path.insert(0, "${reportTools}")
    from k7_report import FIELDS, count_rows

    def write_validation_json():
        count_rows(validation)
        tmp_path = os.path.join(artifact_dir, "validation.json.tmp")
        final_path = os.path.join(artifact_dir, "validation.json")
        with open(tmp_path, "w") as fh:
            json.dump(validation, fh, indent=2, sort_keys=True)
            fh.write("\n")
        os.replace(tmp_path, final_path)

    def run(args, timeout=None, check=False):
        timed_out = False
        output_path = None
        try:
            with tempfile.NamedTemporaryFile(
                "w+", encoding="utf-8", errors="replace", delete=False
            ) as output_file:
                output_path = output_file.name
                proc = subprocess.Popen(
                    args,
                    stdout=output_file,
                    stderr=subprocess.STDOUT,
                    text=True,
                    start_new_session=True,
                )

                try:
                    rc = proc.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    timed_out = True
                    rc = 124
                    try:
                        os.killpg(proc.pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        try:
                            os.killpg(proc.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        try:
                            proc.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            pass

                output_file.flush()

            with open(output_path, "r", errors="replace") as output_file:
                output = output_file.read()
        finally:
            if output_path:
                try:
                    os.unlink(output_path)
                except FileNotFoundError:
                    pass

        if timed_out:
            output = output + f"\nTIMEOUT after {timeout}s\n"

        if check and rc != 0:
            raise RuntimeError(output)

        return rc, output

    def shell(script, timeout=None):
        return run(["bash", "-lc", script], timeout=timeout)

    def record(name, status, output=None, tier="MountedKernelVfs",
               failure_class=None, duration_secs=None, log_path=None):
        assert status in FIELDS, f"invalid validation status: {status}"
        entry = {
            "name": name,
            "status": status,
            "tier": tier,
        }
        if output:
            entry["output"] = output[-6000:]
        if failure_class:
            entry["failure_class"] = failure_class
        if duration_secs is not None:
            entry["duration_secs"] = duration_secs
        if log_path:
            entry["log_path"] = log_path
        validation["results"].append(entry)
        write_validation_json()

    def already_recorded(name):
        return any(row["name"] == name for row in validation["results"])

    def set_active_xfstest(test_name, case_name, stage):
        validation["active_xfstest"] = test_name
        validation["active_xfstest_case"] = case_name
        validation["active_xfstest_stage"] = stage
        validation["active_xfstest_started_monotonic_secs"] = round(time.monotonic(), 3)
        write_validation_json()

    def clear_active_xfstest(test_name):
        if validation.get("active_xfstest") == test_name:
            validation.pop("active_xfstest", None)
            validation.pop("active_xfstest_case", None)
            validation.pop("active_xfstest_stage", None)
            validation.pop("active_xfstest_started_monotonic_secs", None)
            write_validation_json()

    def record_remaining(status, reason, tier="MountedKernelVfs", failure_class=None):
        for test_name in requested_tests:
            if not already_recorded(test_name):
                record(test_name, status, reason, tier=tier, failure_class=failure_class)

    def classify_notrun(reason):
        lower = reason.lower()
        unsupported_needles = [
            "not supported",
            "unsupported",
            "no support",
            "requires a scratch device",
            "scratch device",
            "no scratch",
            "does not support",
            "old kernel/wrong fs",
            "wrong fs",
        ]
        if any(needle in lower for needle in unsupported_needles):
            return "unsupported"
        return "skip"

    def classify_failure(text, rc):
        lower = text.lower()
        if rc in (124, 137):
            return "Hang"
        if "input/output error" in lower or " eio" in lower:
            return "EIOOnValidOp"
        if "wrong errno" in lower:
            return "WrongErrno"
        if "data" in lower and ("mismatch" in lower or "diff" in lower):
            return "SilentDataLoss"
        if "mount" in lower and "failed" in lower:
            return "MountFailure"
        return "XfstestsFailure"

    def read_file(path, limit=20000):
        try:
            with open(path, "r", errors="replace") as fh:
                data = fh.read()
        except FileNotFoundError:
            return ""
        if len(data) > limit:
            return data[-limit:]
        return data

    def read_xfstests_sidecars(results_dir, test_name, limit_per_file=12000, total_limit=60000):
        if not os.path.isdir(results_dir):
            return ""
        interesting_suffixes = (
            ".dmesg",
            ".fsxlog",
            ".fsxops",
            ".full",
            ".log",
            ".notrun",
            ".out.bad",
        )
        candidates = []
        for root, _dirs, files in os.walk(results_dir):
            for filename in files:
                path = os.path.join(root, filename)
                rel = os.path.relpath(path, results_dir)
                rel_lower = rel.lower()
                if not rel.startswith(test_name + "."):
                    continue
                if not rel_lower.endswith(interesting_suffixes):
                    continue
                candidates.append((rel, path))

        parts = []
        total = 0
        for rel, path in sorted(candidates):
            data = read_file(path, limit=limit_per_file)
            if not data:
                continue
            chunk = f"### {rel}\n{data}"
            parts.append(chunk)
            total += len(chunk)
            if total >= total_limit:
                break
        combined = "\n".join(parts)
        if len(combined) > total_limit:
            return combined[-total_limit:]
        return combined

    def copy_tree(src, dst):
        if os.path.exists(src):
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            shutil.copytree(src, dst, dirs_exist_ok=True)

    def collect_failure_diagnostics(case_name):
        diag_rel = os.path.join("xfstests", case_name, "diagnostics")
        diag_dir = os.path.join(artifact_dir, diag_rel)
        os.makedirs(diag_dir, exist_ok=True)
        commands = {
            "mount-info.txt": (
                "set -u; "
                "printf '%s\\n' '### /proc/self/mountinfo'; "
                "awk '$5 == \"/mnt/tidefs\" || $5 == \"/mnt/tidefs-scratch\" {print}' "
                "/proc/self/mountinfo 2>&1 || true; "
                "printf '%s\\n' '### findmnt /mnt'; "
                "findmnt -R /mnt -o TARGET,SOURCE,FSTYPE,OPTIONS -n 2>&1 || true"
            ),
            "dmesg-tidefs-tail.txt": (
                "dmesg --color=never 2>&1 | "
                "grep -iE 'tidefs|VFS|BUG|WARNING|hung|blocked|rcu|I/O error' | "
                "tail -n 400 || true"
            ),
            "processes.txt": (
                "ps -eo pid,ppid,pgid,stat,etimes,wchan:32,comm,args 2>&1 | "
                "grep -E 'tidefs|xfstests|find|stat|mount|umount|python|bash' | "
                "grep -v grep || true"
            ),
            "mount-target-state.txt": (
                "set -u; "
                "printf '%s\\n' '### /mnt/tidefs'; "
                "stat -Lc 'mode=%F inode=%i dev=%D nlink=%h path=%n' /mnt/tidefs 2>&1 || true; "
                "printf '%s\\n' '### /mnt/tidefs/nosuchdir'; "
                "stat -Lc 'mode=%F inode=%i dev=%D nlink=%h path=%n' /mnt/tidefs/nosuchdir 2>&1 || true; "
                "printf '%s\\n' '### root entries'; "
                "ls -lai /mnt/tidefs 2>&1 | sed -n '1,80p' || true; "
                "printf '%s\\n' '### shallow find'; "
                "find /mnt/tidefs -xdev -maxdepth 2 -printf '%y %i %m %p\\n' 2>&1 | sed -n '1,160p' || true"
            ),
            "hung-task-stacks.txt": (
                "set -u; "
                "for pid in $(pgrep -f 'xfstests-check|tests/generic|/mnt/tidefs/nosuchdir|mount|umount|mountpoint' 2>/dev/null || true); do "
                "printf '### pid=%s\\n' \"$pid\"; "
                "ps -o pid,ppid,pgid,stat,etimes,wchan:32,comm,args -p \"$pid\" 2>&1 || true; "
                "printf '%s\\n' '--- syscall'; "
                "cat /proc/$pid/syscall 2>&1 || true; "
                "printf '%s\\n' '--- stack'; "
                "cat /proc/$pid/stack 2>&1 || true; "
                "done"
            ),
            "sysrq-t.txt": (
                "set -u; "
                "echo 1 > /proc/sys/kernel/sysrq 2>/dev/null || true; "
                "before=$(dmesg --color=never 2>/dev/null | wc -l || echo 0); "
                "echo t > /proc/sysrq-trigger 2>/dev/null || true; "
                "sleep 1; "
                "dmesg --color=never 2>&1 | tail -n 800; "
                "printf 'dmesg_lines_before_sysrq=%s\\n' \"$before\""
            ),
            "xfstests-result-files.txt": (
                f"find /tmp/xfstests-runs/{shlex.quote(case_name)}/results "
                "-maxdepth 4 -type f -printf '%p %s bytes\\n' 2>&1 | sort || true"
            ),
            "mount-tree.txt": (
                "if mountpoint -q /mnt/tidefs; then "
                "find /mnt/tidefs -xdev -mindepth 1 -maxdepth 80 "
                "-printf '%y %i %s %p\\n' 2>&1 | sort; "
                "else echo '(not mounted)'; fi"
            ),
            "mount-tree-ls.txt": (
                "if mountpoint -q /mnt/tidefs; then "
                "ls -laiR /mnt/tidefs 2>&1 | head -n 20000; "
                "else echo '(not mounted)'; fi"
            ),
            "mount-find-errors.txt": (
                "if mountpoint -q /mnt/tidefs; then "
                "find /mnt/tidefs -xdev -depth -mindepth 1 -maxdepth 80 "
                "-exec stat -c '%F %i %n' {} \\; 2>&1 >/dev/null; "
                "else echo '(not mounted)'; fi"
            ),
        }
        for filename, script in commands.items():
            wrapped = (
                f"timeout -k 5s {mount_probe_timeout}s "
                f"bash -lc {shlex.quote(script)}"
            )
            rc, out = shell(wrapped, timeout=mount_probe_timeout + 10)
            with open(os.path.join(diag_dir, filename), "w") as fh:
                fh.write(out)
                if out and not out.endswith("\n"):
                    fh.write("\n")
                fh.write(f"exit_code={rc}\n")
                if rc == 124:
                    fh.write(f"diagnostic_timeout_after={mount_probe_timeout}s\n")
        return diag_rel

    def cleanup_xfstests_timeout(test_name, case_name):
        cleanup_rel = os.path.join("xfstests", case_name, "timeout-cleanup.txt")
        cleanup_path = os.path.join(artifact_dir, cleanup_rel)
        os.makedirs(os.path.dirname(cleanup_path), exist_ok=True)

        units = ["fstests-check.scope"]
        for unit_seed in ["fs" + test_name]:
            rc, out = shell(
                "systemd-escape --suffix=scope "
                + shlex.quote(unit_seed)
                + " 2>/dev/null || true",
                timeout=mount_probe_timeout,
            )
            if rc == 0 and out.strip():
                units.append(out.strip().splitlines()[-1])

        process_needles = [
            "xfstests-check",
            f"tests/{test_name}",
            f"/tmp/xfstests-runs/{case_name}",
            "/mnt/tidefs/nosuchdir",
        ]

        with open(cleanup_path, "w") as fh:
            for unit in sorted(set(units)):
                script = (
                    "set +e; "
                    f"systemctl kill --kill-whom=all --signal=KILL {shlex.quote(unit)} 2>&1; "
                    "kill_rc=$?; "
                    f"systemctl reset-failed {shlex.quote(unit)} 2>&1; "
                    "reset_rc=$?; "
                    "printf 'kill_rc=%s reset_rc=%s\\n' \"$kill_rc\" \"$reset_rc\""
                )
                wrapped = (
                    f"timeout -k 5s {mount_probe_timeout}s "
                    f"bash -lc {shlex.quote(script)}"
                )
                rc, out = shell(wrapped, timeout=mount_probe_timeout + 10)
                fh.write(f"### unit {unit}\n")
                fh.write(out)
                if out and not out.endswith("\n"):
                    fh.write("\n")
                fh.write(f"exit_code={rc}\n")
            for needle in process_needles:
                script = f"pkill -KILL -f {shlex.quote(needle)} 2>&1 || true"
                wrapped = (
                    f"timeout -k 5s {mount_probe_timeout}s "
                    f"bash -lc {shlex.quote(script)}"
                )
                rc, out = shell(wrapped, timeout=mount_probe_timeout + 10)
                fh.write(f"### pkill -f {needle}\n")
                fh.write(out)
                if out and not out.endswith("\n"):
                    fh.write("\n")
                fh.write(f"exit_code={rc}\n")
        return cleanup_rel

    def append_record_output(name, suffix):
        for row in reversed(validation["results"]):
            if row["name"] == name:
                row["output"] = (row.get("output", "") + suffix)[-6000:]
                return

    def write_artifacts():
        # Publish a structured checkpoint before collecting logs. Dmesg,
        # journalctl, or diagnostic file copies can hang when the tested
        # filesystem wedged the guest, but the host wrapper still needs a
        # truthful validation.json instead of a generic QEMU timeout.
        write_validation_json()
        shell("dmesg --color=never > /tmp/shared/tidefs-validation/dmesg.log 2>&1 || true",
              timeout=step_timeout)
        shell("journalctl -b --no-pager -n 20000 > /tmp/shared/tidefs-validation/journal.log 2>&1 || true",
              timeout=step_timeout)
        write_validation_json()

    try:
        rc, kernel_ver = run(["uname", "-r"])
        kernel_ver = kernel_ver.strip()
        validation["kernel_version"] = kernel_ver
        record("qemu_boot", "pass", kernel_ver, tier="QemuGuest")
        if kernel_ver != "${linuxKernelStable.modDirVersion}":
            reason = f"expected the pinned stable Linux guest kernel, got {kernel_ver}"
            record("pinned_linux_kernel", "environment-refusal", reason, tier="QemuGuest")
            record_remaining("environment-refusal", reason, tier="QemuGuest")
            write_artifacts()
            sys.exit(0)
        record("pinned_linux_kernel", "pass", kernel_ver, tier="QemuGuest")

        rc, xfstests_path = shell("command -v xfstests-check || true")
        xfstests_path = xfstests_path.strip()
        if not xfstests_path:
            reason = "xfstests-check not found"
            record("xfstests_check_present", "harness-fail", reason,
                   tier="QemuGuest", failure_class="MissingXfstests")
            record_remaining("harness-fail", reason,
                             tier="QemuGuest", failure_class="MissingXfstests")
            write_artifacts()
            sys.exit(0)
        record("xfstests_check_present", "pass", xfstests_path, tier="QemuGuest")

        module_path = "/etc/tidefs/tidefs_posix_vfs.ko"
        rc, modinfo = shell(f"modinfo {module_path} 2>&1 || true")
        record("module_metadata", "pass" if "filename:" in modinfo or "vermagic:" in modinfo else "skip",
               modinfo.strip(), tier="QemuGuest")

        rc, out = shell(f"insmod {module_path} 2>&1")
        if rc != 0:
            reason = f"insmod failed with rc={rc}\n{out}"
            record("module_load", "environment-refusal", reason,
                   tier="QemuGuest", failure_class="KmodLoadFailure")
            record_remaining("environment-refusal", reason,
                             tier="QemuGuest", failure_class="KmodLoadFailure")
            write_artifacts()
            sys.exit(0)
        rc, lsmod = shell("lsmod | grep '^tidefs_posix_vfs' || true")
        record("module_load", "pass", lsmod.strip(), tier="QemuGuest")

        rc, output = run(["${diskTool}", "select"], timeout=step_timeout)
        pool_devices = output.splitlines()
        if (rc or len(pool_devices) != 2 or len(set(pool_devices)) != 2 or
                not all(re.fullmatch(r"/dev/vd[a-z]+", dev) for dev in pool_devices)):
            reason = "could not identify the disposable test and scratch disks: " + output.strip()
            record("pool_device", "harness-fail", reason,
                   tier="QemuGuest", failure_class="MissingPoolDevice")
            record_remaining("harness-fail", reason,
                             tier="QemuGuest", failure_class="MissingPoolDevice")
            write_artifacts()
            sys.exit(0)
        pool_dev = pool_devices[0]
        scratch_dev = pool_devices[1]
        record("pool_device", "pass", pool_dev, tier="QemuGuest")
        record("scratch_device", "pass", scratch_dev, tier="QemuGuest")

        setup_script = textwrap.dedent(f"""
          set -euo pipefail
          mkdir -p /mnt/tidefs /mnt/tidefs-scratch /tmp/xfstests-runs /run/tidefs-xfstests-bin
          mkdir -p /sys/kernel/debug
          mountpoint -q /sys/kernel/debug || mount -t debugfs debugfs /sys/kernel/debug 2>/dev/null || true
          cat > /run/tidefs-xfstests-bin/mkfs.tidefs <<'MKFSTIDEFS'
          #! /bin/sh
          exec ${diskTool} format "$@"
          MKFSTIDEFS
          chmod 0755 /run/tidefs-xfstests-bin/mkfs.tidefs
          mount_tidefs_test_dev() {{
            local dev="$1"
            local mnt="$2"
            echo "=== mount_tidefs_test_dev begin dev=$dev mnt=$mnt ==="
            command -v mount || true
            mount --version | head -n 1 || true
            grep -w tidefs /proc/filesystems || true
            findmnt -rn "$mnt" -o TARGET,SOURCE,FSTYPE,OPTIONS 2>/dev/null || true
            timeout -k 10s 90s mount -i -v -t tidefs "$dev" "$mnt"
            local mount_rc="$?"
            findmnt -rn "$mnt" -o TARGET,SOURCE,FSTYPE,OPTIONS 2>/dev/null || true
            if [ "$mount_rc" -ne 0 ]; then
              echo "mount -i -v -t tidefs returned rc=$mount_rc" >&2
              dmesg --color=never | grep -iE 'tidefs|mount|VFS' | tail -120 >&2 || true
              return "$mount_rc"
            fi
            if ! mountpoint -q "$mnt"; then
              echo "mount -i -v -t tidefs returned success but $mnt is not a mountpoint" >&2
              cat /proc/filesystems >&2 || true
              dmesg --color=never | grep -iE 'tidefs|mount|VFS' | tail -120 >&2 || true
              return 32
            fi
            echo "=== mount_tidefs_test_dev mounted ==="
          }}
          ${diskTool} ready test {pool_dev} || exit 79
          ${diskTool} ready scratch {scratch_dev} || exit 79
          tidefsctl pool create --no-mount k7_vfs_xfstests_pool --devices {pool_dev} --json
          mount_tidefs_test_dev {pool_dev} /mnt/tidefs
          cat > /tmp/xfstests-tidefs.config <<'EOF'
          export FSTYP=tidefs
          export TEST_DEV={pool_dev}
          export TEST_DIR=/mnt/tidefs
          export SCRATCH_DEV={scratch_dev}
          export SCRATCH_MNT=/mnt/tidefs-scratch
          export EMAIL=root@localhost
          export RECREATE_TEST_DEV=true
          export KEEP_DMESG=yes
          EOF
        """)
        # Keep nounset inside setup: the login shell's logout hook must not mask its status.
        rc, out = shell("(\n" + setup_script + "\n)", timeout=max(180, step_timeout * 2))
        if rc != 0:
            reason = f"TideFS mount/setup failed with rc={rc}\n{out}"
            failure = classify_failure(reason, rc)
            if rc == 79:
                record("mount_kernel_vfs", "harness-fail", reason, failure_class="NoPoolMountWitness")
                record_remaining("deferred", reason, failure_class="NoPoolMountWitness")
            else:
                record("mount_kernel_vfs", "product-fail", reason, failure_class=failure)
                record_remaining("product-fail", reason, failure_class=failure)
            write_artifacts()
            sys.exit(0)

        def guard(action, target, device, *args, timeout=None):
            return run([sys.executable, "${flake.outPath}/proofs/xfstests/k7_pool_mount.py", action, target, device, *args],
                       timeout=mount_probe_timeout if timeout is None else timeout)

        def ensure_test_mount(row_name, initial=False):
            target = "/mnt/tidefs"
            rc, detail = guard("chmod" if initial else "probe", target, pool_dev)
            restore = rc == 3 and not initial
            if restore:
                # Only a positively absent mount may be restored between rows.
                rc, detail = run(["mount", "-i", "-v", "-t", "tidefs", pool_dev, target], timeout=step_timeout)
                if rc:
                    record(row_name, "product-fail", detail, failure_class=classify_failure(detail, rc))
                    return False
                rc, detail = guard("chmod", target, pool_dev)
            if rc:
                record(row_name, "harness-fail", f"pool mount not verified (exit {rc}): {detail}",
                       failure_class="NoPoolMountWitness")
                return False
            if initial or restore:
                record(row_name, "pass", detail.strip())
            return True

        def prepare_pool():
            # Never unmount an unknown scratch filesystem or clear an unverified test tree.
            scratch = "/mnt/tidefs-scratch"
            rc, detail = guard("probe", scratch, scratch_dev)
            if rc == 0:
                rc, detail = run(["umount", scratch], timeout=step_timeout)
                if rc:
                    return False, f"scratch unmount failed (exit {rc}): {detail}"
                rc, detail = guard("probe", scratch, scratch_dev)
            if rc != 3:
                return False, f"scratch mount not vacant (exit {rc}): {detail}"
            rc, detail = guard("empty", "/mnt/tidefs", pool_dev, timeout=step_timeout)
            if rc:
                return False, f"test pool cleanup failed (exit {rc}): {detail}"
            rc, detail = guard("probe", "/mnt/tidefs", pool_dev)
            return rc == 0, f"test pool after cleanup (exit {rc}): {detail}"

        if not ensure_test_mount("mount_kernel_vfs", initial=True):
            record_remaining("deferred", "initial TideFS mount not verified", failure_class="NoPoolMountWitness")
            write_artifacts()
            sys.exit(0)

        range_probes = {
            "tidefs/collapse-blocks": ("${rangeProbe "collapse-blocks" "collapse_blocks.c"}", "CollapseBlocks"),
            "tidefs/punch-zero": ("${rangeProbe "punch-zero" "punch_zero.c"}", "PunchZero"),
            "tidefs/reserve-holes": ("${rangeProbe "reserve-holes" "reserve_holes.c"}", "ReserveHoles"),
            "tidefs/truncate-regrow": ("${rangeProbe "truncate-regrow" "truncate_regrow.c"}", "TruncateRegrow"),
            "tidefs/write-overlap": ("${rangeProbe "write-overlap" "write_overlap.c"}", "WriteOverlap"),
            "tidefs/direct-read-prefix": ("${rangeProbe "direct-read-prefix" "direct_read_prefix.c"}", "DirectReadPrefix"),
            "tidefs/direct-write-position": ("${rangeProbe "direct-write-position" "direct_write_position.c"}", "DirectWritePosition"),
            "tidefs/fiemap-alignment": ("${rangeProbe "fiemap-alignment" "fiemap_alignment.c"}", "FiemapAlignment"),
            "tidefs/fiemap-last": ("${rangeProbe "fiemap-last" "fiemap_last.c"}", "FiemapLast"),
            "tidefs/sparse-seek": ("${rangeProbe "sparse-seek" "sparse_seek.c"}", "SparseSeek"),
            "tidefs/keep-size": ("${rangeProbe "keep-size" "keep_size.c"}", "KeepSize"),
        }
        # The launcher validated the immutable selection before starting QEMU.
        for index, test_name in enumerate(requested_tests):
            case_name = test_name.replace("/", "_")
            before_row = "mount_kernel_vfs_before_" + case_name
            if not ensure_test_mount(before_row):
                reason = f"TideFS mount unavailable before {test_name}"
                record_remaining("deferred", reason, failure_class="NoPoolMountWitness")
                break

            if test_name in range_probes:
                set_active_xfstest(test_name, case_name, "mounted-product-check")
                start = time.monotonic()
                program, kind = range_probes[test_name]
                rc, output = guard("run", "/mnt/tidefs", pool_dev, program, timeout=per_test_timeout)
                status = {0: "pass", 4: "product-fail"}.get(rc, "harness-fail")
                record(test_name, status, output.strip(), duration_secs=round(time.monotonic() - start, 3),
                       failure_class={0: None, 4: kind + "Mismatch"}.get(rc, "No" + kind + "Witness"))
                clear_active_xfstest(test_name)
                continue

            if test_name == "tidefs/mknod-acl-inheritance":
                run_script = textwrap.dedent("""
                  set -euo pipefail
                  parent=$(mktemp -d /mnt/tidefs/.tidefs-mknod-acl-inheritance.XXXXXX)
                  trap 'rm -f -- "$parent/pipe"; rmdir -- "$parent"' EXIT
                  setfacl -m 'd:u::rwx,d:u:12345:rw-,d:g::r--,d:m::rw-,d:o::---' "$parent"
                  (umask 077; mknod "$parent/pipe" p)
                  test -p "$parent/pipe"
                  mode="$(stat -c %a "$parent/pipe")"
                  acl="$(getfacl -cpn "$parent/pipe")"
                  printf 'type=fifo mode=%s\\n%s\\n' "$mode" "$acl"
                  test "$mode" = 660
                  for expected in \\
                    'user::rw-' \\
                    'user:12345:rw-' \\
                    'group::r--' \\
                    'mask::rw-' \\
                    'other::---'; do
                    printf '%s\\n' "$acl" | grep -Fqx -- "$expected"
                  done
                  if printf '%s\\n' "$acl" | grep -q '^default:'; then
                    exit 1
                  fi
                """)
                set_active_xfstest(test_name, case_name, "mounted-product-check")
                start = time.time()
                rc, output = shell(run_script, timeout=per_test_timeout)
                duration = time.time() - start
                if rc == 0:
                    record(test_name, "pass", output.strip(),
                           duration_secs=round(duration, 3))
                else:
                    record(test_name, "product-fail", output.strip(),
                           failure_class=classify_failure(output, rc),
                           duration_secs=round(duration, 3))
                clear_active_xfstest(test_name)
                continue

            ok, detail = prepare_pool()
            if not ok:
                record(test_name, "harness-fail", detail, failure_class="UnsafePoolCleanup")
                record_remaining("deferred", "not run after pool cleanup refusal", failure_class="UnsafePoolCleanup")
                break

            case_dir = f"/tmp/xfstests-runs/{case_name}"
            quoted_test = shlex.quote(test_name)
            run_script = textwrap.dedent(f"""
              set -eu
              rm -rf {case_dir}
              mkdir {case_dir}
              cd {case_dir}
              TIDEFS_CAPTURE_COMPANION=1 TIDEFS_CAPTURE_ATIME=1 TIDEFS_CAPTURE_SYMLINKS=1 TIDEFS_CAPTURE_PERMNAME=1 TIDEFS_CAPTURE_NAMETEST=1 TIDEFS_CAPTURE_ZERORANGE=1 TIDEFS_CAPTURE_EXTENTMAP=1 TIDEFS_CAPTURE_DBRECORDS=1 TIDEFS_CAPTURE_DIRSTRESS=1 TIDEFS_CAPTURE_COLLAPSE=1 TIDEFS_CAPTURE_FSSTRESS=1 PATH=/run/tidefs-xfstests-bin:$PATH \\
                HOST_OPTIONS=/tmp/xfstests-tidefs.config \\
                timeout -k 15s {per_test_timeout}s xfstests-check {quoted_test}
            """)

            set_active_xfstest(test_name, case_name, "xfstests-check")
            start = time.time()
            rc, stdout = shell(run_script, timeout=per_test_timeout + 45)
            duration = time.time() - start
            results_dir = os.path.join(case_dir, "results")
            check_log = os.path.join(results_dir, "check.log")
            check_text = read_file(check_log)
            bad_path = os.path.join(results_dir, test_name + ".out.bad")
            full_path = os.path.join(results_dir, test_name + ".full")
            notrun_path = os.path.join(results_dir, test_name + ".notrun")
            bad_text = read_file(bad_path)
            full_text = read_file(full_path)
            notrun_text = read_file(notrun_path)
            sidecar_text = read_xfstests_sidecars(results_dir, test_name)
            combined = "\n".join(
                part for part in [stdout, check_text, bad_text, full_text, sidecar_text] if part
            )
            guest_log_path = f"xfstests/{case_name}"
            copy_tree(results_dir, os.path.join(artifact_dir, guest_log_path, "results"))

            if rc in (124, 137):
                output = combined or f"xfstests timed out with rc={rc}"
                record(test_name, "product-fail", output,
                       failure_class="Hang",
                       duration_secs=round(duration, 3),
                       log_path=guest_log_path)
                clear_active_xfstest(test_name)
                write_validation_json()
                diag_rel = collect_failure_diagnostics(case_name)
                cleanup_rel = cleanup_xfstests_timeout(test_name, case_name)
                append_record_output(
                    test_name,
                    f"\n\nfailure_diagnostics={diag_rel}"
                    f"\ntimeout_cleanup={cleanup_rel}",
                )
                write_validation_json()
                reason = (
                    f"not run after {test_name} timed out; rerun remaining rows "
                    "in a fresh QEMU validation invocation to avoid contaminated "
                    "kernel, mount, or xfstests child-process state"
                )
                for remaining in requested_tests[index + 1:]:
                    if not already_recorded(remaining):
                        record(remaining, "deferred", reason,
                               failure_class="TimeoutContaminatedVm")
                break
            elif not os.path.lexists(bad_path) and os.path.lexists(notrun_path):
                # The check script can leave a reason file before it finishes.
                # Do not let that file downgrade a failed or incomplete run.
                if (rc == 0 and os.path.isfile(notrun_path) and not os.path.islink(notrun_path)
                        and notrun_text.strip() and os.path.isfile(check_log) and not os.path.islink(check_log)
                        and run(["${pkgs.gawk}/bin/awk", "-v", "row=" + test_name, "-v", "expect=skip",
                                 "-f", "/etc/tidefs/xfstests-single-pass.awk", check_log])[0] == 0):
                    record(test_name, classify_notrun(notrun_text), notrun_text,
                           duration_secs=round(duration, 3), log_path=guest_log_path)
                else:
                    record(test_name, "harness-fail", f"inconsistent xfstests skip evidence (check exit {rc})",
                           failure_class="NoXfstestsSkipWitness", duration_secs=round(duration, 3), log_path=guest_log_path)
                clear_active_xfstest(test_name)
            elif rc == 0 and not os.path.lexists(bad_path):
                summary_rc, detail = run(["${pkgs.gawk}/bin/awk", "-v", "row=" + test_name,
                                        "-f", "/etc/tidefs/xfstests-single-pass.awk", check_log])
                failure_class = "NoXfstestsRowWitness"
                failure_status = "harness-fail"
                extra_oracles = {
                    "generic/001": ("companion", "NoXfstestsCopyChainWitness"),
                    "generic/002": ("companion", "NoXfstestsLinksWitness"),
                    "generic/003": ("atime", "NoXfstestsTimestampWitness"),
                    "generic/004": ("companion", "NoXfstestsTmpfileWitness"),
                    "generic/005": ("symlinks", "NoXfstestsSymlinkWitness"),
                    "generic/006": ("permname", "NoXfstestsPermnameWitness"),
                    "generic/007": ("nametest", "NoXfstestsNametestWitness"),
                    "generic/008": ("zerorange", "NoXfstestsZeroRangeWitness"),
                    "generic/009": ("extentmap", "NoXfstestsFiemapWitness"),
                    "generic/010": ("dbrecords", "NoXfstestsDbRecordsWitness"),
                    "generic/011": ("dirstress", "NoXfstestsDirStressWitness"),
                    "generic/012": ("collapse", "NoXfstestsCollapseWitness"),
                    "generic/013": ("fsstress", "NoXfstestsFsStressWitness"),
                }
                if summary_rc == 0 and test_name in extra_oracles:
                    kind, failure_class = extra_oracles[test_name]
                    try:
                        checker = [f"${xfstests}/lib/xfstests/src/tidefs-check-{kind}",
                                   os.path.join(results_dir, test_name + "." + kind)]
                        if kind == "atime":
                            checker.extend(["tidefs", scratch_dev])
                        elif kind in ("zerorange", "extentmap", "collapse"):
                            checker.extend(["tidefs", pool_dev, "/mnt/tidefs"])
                        summary_rc, detail = run(checker)
                    except OSError as err:
                        summary_rc, detail = 2, str(err)
                    if kind == "companion" and summary_rc == 1:
                        failure_class, failure_status = "MountedObservationMismatch", "product-fail"
                    elif kind == "atime" and summary_rc == 1:
                        failure_class, failure_status = "TimestampChangeMismatch", "product-fail"
                    elif kind == "atime" and summary_rc == 3:
                        failure_class = "StrictReadOnlyAtimeNotObserved"
                    elif kind == "symlinks" and summary_rc == 1:
                        failure_class, failure_status = "SymlinkResolutionMismatch", "product-fail"
                    elif kind == "permname" and summary_rc == 1:
                        failure_class, failure_status = "PermnameDirectoryMismatch", "product-fail"
                    elif kind == "nametest" and summary_rc == 1:
                        failure_class, failure_status = "NametestHistoryMismatch", "product-fail"
                    elif kind == "zerorange" and summary_rc == 1:
                        failure_class, failure_status = "ZeroRangeDataMismatch", "product-fail"
                    elif kind == "extentmap" and summary_rc == 1:
                        failure_class, failure_status = "LogicalExtentMapMismatch", "product-fail"
                    elif kind == "dbrecords" and summary_rc == 1:
                        failure_class, failure_status = "DbRecordMismatch", "product-fail"
                    elif kind == "dirstress" and summary_rc == 1:
                        failure_class, failure_status = "DirStressWorkerMismatch", "product-fail"
                    elif kind == "collapse" and summary_rc == 1:
                        failure_class, failure_status = "CollapseDataMismatch", "product-fail"
                    elif kind == "fsstress" and summary_rc == 1:
                        failure_class, failure_status = "FsStressHistoryMismatch", "product-fail"
                if summary_rc == 0:
                    record(test_name, "pass", check_text.strip(),
                           duration_secs=round(duration, 3), log_path=guest_log_path)
                else:
                    record(test_name, failure_status, detail or check_text or "missing row summary",
                           failure_class=failure_class,
                           duration_secs=round(duration, 3), log_path=guest_log_path)
                clear_active_xfstest(test_name)
            elif "no qualified output" in combined.lower():
                output = combined or "xfstests did not provide qualified golden output"
                record(test_name, "harness-fail", output,
                       failure_class="MissingQualifiedOutput",
                       duration_secs=round(duration, 3),
                       log_path=guest_log_path)
                clear_active_xfstest(test_name)
                write_validation_json()
                diag_rel = collect_failure_diagnostics(case_name)
                append_record_output(test_name, f"\n\nfailure_diagnostics={diag_rel}")
                write_validation_json()
            else:
                output = combined or f"xfstests exited with rc={rc}"
                record(test_name, "product-fail", output,
                       failure_class=classify_failure(combined, rc),
                       duration_secs=round(duration, 3),
                       log_path=guest_log_path)
                clear_active_xfstest(test_name)
                write_validation_json()
                diag_rel = collect_failure_diagnostics(case_name)
                append_record_output(test_name, f"\n\nfailure_diagnostics={diag_rel}")
                write_validation_json()

            if index + 1 < len(requested_tests):
                after_row = "mount_kernel_vfs_after_" + case_name
                if not ensure_test_mount(after_row):
                    reason = f"TideFS mount unavailable after {test_name}"
                    record_remaining("deferred", reason, failure_class="NoPoolMountWitness")
                    break

        write_artifacts()
        # The disposable guest powers off after writing its report. Do not
        # unmount an unverified (or timeout-contaminated) path here.
    except Exception as exc:
        reason = f"harness exception: {exc}"
        record("guest_harness_exception", "harness-fail", reason,
               tier="QemuGuest", failure_class="HarnessException")
        record_remaining("harness-fail", reason,
                         tier="QemuGuest", failure_class="HarnessException")
        write_artifacts()
  '';

  nixos = pkgs.nixos ({ lib, pkgs, ... }: {
    imports = [
      "${flake.inputs.nixpkgs}/nixos/modules/virtualisation/qemu-vm.nix"
    ];

    system.stateVersion = "25.11";
    boot.kernelPackages = lib.mkForce (pkgs.linuxPackagesFor linuxKernelStable);
    boot.initrd.availableKernelModules = lib.mkForce [
      "9p"
      "9pnet"
      "9pnet_virtio"
      "virtio_pci"
      "virtio_blk"
      "virtio_console"
    ];
    boot.initrd.kernelModules = lib.mkForce [
      "9p"
      "9pnet"
      "9pnet_virtio"
      "virtio_balloon"
      "virtio_console"
    ];
    boot.kernelParams = [
      "systemd.default_device_timeout_sec=600s"
      "rd.systemd.default_device_timeout_sec=600s"
      "nosmp"
      "maxcpus=1"
      "clocksource=acpi_pm"
      "tsc=unstable"
      "rcu_cpu_stall_timeout=120"
    ];

    environment.etc."tidefs/tidefs_posix_vfs.ko".source = effectiveModulePath;
    environment.etc."tidefs/xfstests-requested.json".source = testsJson;
    environment.etc."tidefs/xfstests-single-pass.awk".source = "${flake.outPath}/scripts/xfstests-single-pass.awk";
    environment.etc."tidefs/k7-vfs-xfstests-guest.py".source = guestHarness;
    environment.systemPackages = [
      tidefsPackage
      xfstests
      pkgs.acl
      pkgs.attr
      pkgs.bash
      pkgs.bc
      pkgs.coreutils
      pkgs.diffutils
      pkgs.e2fsprogs
      pkgs.file
      pkgs.findutils
      pkgs.fio
      pkgs.gawk
      pkgs.gnugrep
      pkgs.gnused
      pkgs.jq
      pkgs.kmod
      pkgs.lvm2
      pkgs.perl
      pkgs.procps
      pkgs.psmisc
      pkgs.python3
      pkgs.util-linux
      pkgs.which
      pkgs.xfsprogs
    ];

    networking.useDHCP = lib.mkForce false;
    users.users.root.initialHashedPassword = "";
    systemd.services."getty@tty1".enable = lib.mkForce false;
    systemd.services."serial-getty@ttyS0".enable = lib.mkForce false;
    virtualisation.cores = 1;
    # udev's close-write probe otherwise takes the same exclusive lock as pool create.
    # Only the disposable fixtures and the formatter's size-limited views are exempt.
    services.udev.extraRules = ''
      SUBSYSTEM=="block", KERNEL=="vd*", ATTR{serial}=="${testSerial}|${scratchSerial}", OPTIONS:="nowatch"
      SUBSYSTEM=="block", KERNEL=="dm-*", ATTR{dm/name}=="tidefs-xfstests-*", OPTIONS:="nowatch"
    '';
    virtualisation.emptyDiskImages = map (serial: {
      size = diskSizeMb;
      driveConfig.deviceExtraOpts.serial = serial;
    }) [ testSerial scratchSerial ];
    virtualisation.graphics = false;
    virtualisation.memorySize = 4096;
    virtualisation.mountHostNixStore = true;

    systemd.services.tidefs-k7-vfs-xfstests = {
      description = "TideFS pinned Linux kernel VFS xfstests validation";
      wantedBy = [ "multi-user.target" ];
      after = [ "local-fs.target" ];
      serviceConfig = {
        Type = "oneshot";
        StandardOutput = "journal+console";
        StandardError = "journal+console";
      };
      path = [
        pkgs.bash
        pkgs.coreutils
        pkgs.diffutils # cmp verifies the exact per-row companion report.
        pkgs.systemd
        pkgs.util-linux # Direct mount/umount calls do not use a login shell.
      ];
      script = ''
        set +e
        export TIDEFS_SHARED_DIR=/tmp/shared
        mkdir -p /tmp/shared/tidefs-validation
        ${pkgs.python3}/bin/python3 /etc/tidefs/k7-vfs-xfstests-guest.py
        rc=$?
        echo "$rc" > /tmp/shared/tidefs-validation/guest-exit-code
        sync
        systemctl poweroff --force --force --no-wall || poweroff -f || true
        exit 0
      '';
    };
  });

  vm = nixos.config.system.build.vm;
  vmRunner = pkgs.lib.getExe vm;
in
pkgs.writeShellScriptBin "tidefs-k7-vfs-xfstests-vm-runner" ''
  set -euo pipefail

  shared_dir=""

  usage() {
    cat <<EOF
Usage: tidefs-k7-vfs-xfstests-vm-runner --shared-dir DIR

Launch the generated NixOS VM outside the Nix build sandbox and write validation
to DIR/tidefs-validation.
EOF
  }

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --shared-dir)
        [ "$#" -ge 2 ] || { echo "ERROR: --shared-dir requires a path" >&2; exit 2; }
        shared_dir="$2"
        shift 2
        ;;
      --help|-h)
        usage
        exit 0
        ;;
      *)
        echo "ERROR: unknown option: $1" >&2
        usage >&2
        exit 2
        ;;
    esac
  done

  if [ -z "$shared_dir" ]; then
    echo "ERROR: missing --shared-dir" >&2
    usage >&2
    exit 2
  fi

  # Direct invocation must enforce the same row namespace as the outer CLI.
  ${pkgs.python3}/bin/python3 ${reportTools}/k7_selection.py check-json ${testsJson}
  shared_dir="$(${pkgs.coreutils}/bin/realpath -m "$shared_dir")"
  mkdir -p "$shared_dir/tidefs-validation"

  run_dir="$(${pkgs.coreutils}/bin/mktemp -d "''${TMPDIR:-/tmp}/tidefs-k7-vfs-xfstests-vm.XXXXXXXXXX")"
  cleanup() {
    rm -rf "$run_dir"
  }
  trap cleanup EXIT

  export SHARED_DIR="$shared_dir"
  export TMPDIR="$run_dir/tmp"
  export USE_TMPDIR=1
  export NIX_DISK_IMAGE="$run_dir/nixos.qcow2"
  export QEMU_KERNEL_PARAMS="console=ttyS0 systemd.journald.forward_to_console=1 nosmp maxcpus=1 clocksource=acpi_pm tsc=unstable rcu_cpu_stall_timeout=120 ''${QEMU_KERNEL_PARAMS:-}"
  export TIDEFS_K7_TFS_XFSTESTS_QEMU_ACCEL="''${TIDEFS_K7_TFS_XFSTESTS_QEMU_ACCEL:-kvm:tcg}"
  export TIDEFS_K7_TFS_XFSTESTS_DISABLE_HOST_TIMEOUT="''${TIDEFS_K7_TFS_XFSTESTS_DISABLE_HOST_TIMEOUT:-0}"
  case "$TIDEFS_K7_TFS_XFSTESTS_QEMU_ACCEL" in
    *[!A-Za-z0-9:._-]*|"")
      echo "ERROR: unsafe TIDEFS_K7_TFS_XFSTESTS_QEMU_ACCEL: $TIDEFS_K7_TFS_XFSTESTS_QEMU_ACCEL" >&2
      exit 2
      ;;
  esac
  case "$TIDEFS_K7_TFS_XFSTESTS_DISABLE_HOST_TIMEOUT" in
    0|1)
      ;;
    *)
      echo "ERROR: unsafe TIDEFS_K7_TFS_XFSTESTS_DISABLE_HOST_TIMEOUT: $TIDEFS_K7_TFS_XFSTESTS_DISABLE_HOST_TIMEOUT" >&2
      exit 2
      ;;
  esac
  mkdir -p "$TMPDIR"

  qemu_log="$shared_dir/tidefs-validation/qemu.log"
  qemu_wrapper_log="$shared_dir/tidefs-validation/qemu-wrapper.log"

  local_vm_runner="$run_dir/run-nixos-vm"
  cp ${vmRunner} "$local_vm_runner"
  chmod u+w "$local_vm_runner"
  qemu_log_sed="$(${pkgs.coreutils}/bin/printf '%s' "$qemu_log" | ${pkgs.gnused}/bin/sed 's/[&\\]/\\&/g')"
  ${pkgs.gnused}/bin/sed -i \
    -e "s/-machine accel=kvm:tcg/-machine accel=$TIDEFS_K7_TFS_XFSTESTS_QEMU_ACCEL/" \
    -e "s|-nographic|-display none -serial file:$qemu_log_sed -monitor none|" \
    "$local_vm_runner"

  echo "tidefs_k7_xfstests.boundary=outside-nix-build-sandbox"
  echo "tidefs_k7_xfstests.vm_runner=${vmRunner}"
  echo "tidefs_k7_xfstests.qemu_accel=$TIDEFS_K7_TFS_XFSTESTS_QEMU_ACCEL"
  echo "tidefs_k7_xfstests.qemu_log=$qemu_log"
  echo "tidefs_k7_xfstests.qemu_wrapper_log=$qemu_wrapper_log"
  echo "tidefs_k7_xfstests.shared_dir=$shared_dir"
  echo "tidefs_k7_xfstests.timeout_seconds=${toString timeoutSec}"
  echo "tidefs_k7_xfstests.host_timeout_disabled=$TIDEFS_K7_TFS_XFSTESTS_DISABLE_HOST_TIMEOUT"
  echo "tidefs_k7_xfstests.local_host_kernel_used=false"

  write_missing_validation_json() {
    local reason="$1"
    local validation_json="$shared_dir/tidefs-validation/validation.json"

    if [ -f "$validation_json" ]; then
      return 0
    fi
    ${pkgs.jq}/bin/jq -n \
      --arg reason "$reason" \
      --argjson requested '${builtins.toJSON requestedTests}' \
      '{
        test: "tidefs-k7-vfs-xfstests-validation",
        version: 4,
        harness: "nixos-vm-outside-nix-sandbox-upstream-xfstests",
        scope: "kernel-vfs-pinned-linux",
        execution_boundary: "qemu-launched-outside-nix-build-sandbox",
        local_host_kernel_used: false,
        requested_tests: $requested,
        results: ([{
          name: "guest_validation_missing",
          status: "harness-fail",
          tier: "QemuGuest",
          failure_class: "QemuGuestValidationMissing",
          output: $reason
        }] + ($requested | map({
          name: .,
          status: "harness-fail",
          tier: "QemuGuest",
          failure_class: "QemuGuestValidationMissing",
          output: $reason
        }))),
        passed: 0,
        product_failures: 0,
        harness_failures: ($requested | length),
        environment_refusals: 0,
        skipped: 0,
        unsupported: 0,
        deferred: 0,
        failed: ($requested | length),
        requested_result_count: ($requested | length),
        infrastructure_result_count: 1,
        infrastructure_passed: 0,
        infrastructure_product_failures: 0,
        infrastructure_harness_failures: 1,
        infrastructure_environment_refusals: 0,
        infrastructure_skipped: 0,
        infrastructure_unsupported: 0,
        infrastructure_deferred: 0,
        artifacts: { qemu: "qemu.log", qemu_wrapper: "qemu-wrapper.log" }
      }' > "$validation_json"
  }

  QEMU_RUNNER_PID=""
  interrupt_qemu_runner() {
    local rc="$1"
    local signal_name="$2"
    trap "" HUP INT TERM

    if [ -n "$QEMU_RUNNER_PID" ]; then
      kill -TERM "$QEMU_RUNNER_PID" 2>/dev/null || true
      wait "$QEMU_RUNNER_PID" 2>/dev/null || true
      QEMU_RUNNER_PID=""
    fi
    ${pkgs.python3}/bin/python3 ${reportTools}/k7_report.py ${testsJson} \
      "$shared_dir/tidefs-validation/validation.json" --launcher-signal "$signal_name" || \
      echo "ERROR: could not finalize interrupted QEMU report" >&2
    exit "$rc"
  }
  trap 'interrupt_qemu_runner 129 HUP' HUP
  trap 'interrupt_qemu_runner 130 INT' INT
  trap 'interrupt_qemu_runner 143 TERM' TERM

  set +e
  if [ "$TIDEFS_K7_TFS_XFSTESTS_DISABLE_HOST_TIMEOUT" = 1 ]; then
    "$local_vm_runner" > "$qemu_wrapper_log" 2>&1 &
  else
    ${pkgs.coreutils}/bin/timeout --foreground --kill-after=60s ${toString timeoutSec} \
      "$local_vm_runner" > "$qemu_wrapper_log" 2>&1 &
  fi
  QEMU_RUNNER_PID=$!
  wait "$QEMU_RUNNER_PID"
  vm_rc=$?
  QEMU_RUNNER_PID=""
  set -e

  if [ "$vm_rc" -ne 0 ]; then
    echo "tidefs_k7_xfstests.qemu_exit=$vm_rc"
    echo "tidefs_k7_xfstests.qemu_log=$qemu_log"
    echo "tidefs_k7_xfstests.qemu_wrapper_log=$qemu_wrapper_log"
    ${pkgs.coreutils}/bin/tail -n 80 "$qemu_wrapper_log" >&2 || true
    ${pkgs.coreutils}/bin/tail -n 200 "$qemu_log" >&2 || true
  fi

  if [ "$vm_rc" -ne 0 ] && [ ! -f "$shared_dir/tidefs-validation/validation.json" ]; then
    if [ "$vm_rc" -eq 124 ] || [ "$vm_rc" -eq 137 ]; then
      ${pkgs.jq}/bin/jq -n \
        --arg rc "$vm_rc" \
        --arg log "qemu.log" \
        --argjson requested '${builtins.toJSON requestedTests}' \
        '{
          test: "tidefs-k7-vfs-xfstests-validation",
          version: 4,
          harness: "nixos-vm-outside-nix-sandbox-upstream-xfstests",
          scope: "kernel-vfs-pinned-linux",
          execution_boundary: "qemu-launched-outside-nix-build-sandbox",
          local_host_kernel_used: false,
          requested_tests: $requested,
          results: ([{
            name: "qemu_guest_timeout",
            status: "harness-fail",
            tier: "QemuGuest",
            failure_class: "QemuGuestTimeout",
            output: ("QEMU runner timed out before guest validation JSON with rc=" + $rc + "; inspect qemu.log and qemu-wrapper.log")
          }] + ($requested | map({
            name: .,
            status: "harness-fail",
            tier: "QemuGuest",
            failure_class: "QemuGuestTimeout",
            output: ("QEMU runner timed out before guest validation JSON with rc=" + $rc + "; inspect qemu.log and qemu-wrapper.log")
          }))),
          passed: 0,
          product_failures: 0,
          harness_failures: ($requested | length),
          environment_refusals: 0,
          skipped: 0,
          unsupported: 0,
          deferred: 0,
          failed: ($requested | length),
          requested_result_count: ($requested | length),
          infrastructure_result_count: 1,
          infrastructure_passed: 0,
          infrastructure_product_failures: 0,
          infrastructure_harness_failures: 1,
          infrastructure_environment_refusals: 0,
          infrastructure_skipped: 0,
          infrastructure_unsupported: 0,
          infrastructure_deferred: 0,
          artifacts: { qemu: $log, qemu_wrapper: "qemu-wrapper.log" }
        }' > "$shared_dir/tidefs-validation/validation.json"
    else
      ${pkgs.jq}/bin/jq -n \
        --arg rc "$vm_rc" \
        --arg log "qemu.log" \
        --argjson requested '${builtins.toJSON requestedTests}' \
        '{
          test: "tidefs-k7-vfs-xfstests-validation",
          version: 4,
          harness: "nixos-vm-outside-nix-sandbox-upstream-xfstests",
          scope: "kernel-vfs-pinned-linux",
          execution_boundary: "qemu-launched-outside-nix-build-sandbox",
          local_host_kernel_used: false,
          requested_tests: $requested,
          results: ([{
            name: "qemu_launch",
            status: "environment-refusal",
            tier: "QemuGuest",
            failure_class: "QemuLaunchFailure",
            output: ("QEMU runner exited before guest validation with rc=" + $rc)
          }] + ($requested | map({
            name: .,
            status: "environment-refusal",
            tier: "QemuGuest",
            failure_class: "QemuLaunchFailure",
            output: ("QEMU runner exited before guest validation with rc=" + $rc)
          }))),
          passed: 0,
          product_failures: 0,
          harness_failures: 0,
          environment_refusals: ($requested | length),
          skipped: 0,
          unsupported: 0,
          deferred: 0,
          failed: 0,
          requested_result_count: ($requested | length),
          infrastructure_result_count: 1,
          infrastructure_passed: 0,
          infrastructure_product_failures: 0,
          infrastructure_harness_failures: 0,
          infrastructure_environment_refusals: 1,
          infrastructure_skipped: 0,
          infrastructure_unsupported: 0,
          infrastructure_deferred: 0,
          artifacts: { qemu: $log, qemu_wrapper: "qemu-wrapper.log" }
      }' > "$shared_dir/tidefs-validation/validation.json"
    fi
  elif [ -f "$shared_dir/tidefs-validation/validation.json" ]; then
    # Machine exit (including zero) is not evidence that every row finished.
    ${pkgs.python3}/bin/python3 ${reportTools}/k7_report.py ${testsJson} \
      "$shared_dir/tidefs-validation/validation.json" "$vm_rc"
  fi

  if [ ! -f "$shared_dir/tidefs-validation/validation.json" ]; then
    echo "ERROR: VM completed without validation.json; writing harness-fail validation" >&2
    ${pkgs.coreutils}/bin/tail -n 80 "$qemu_wrapper_log" >&2 || true
    ${pkgs.coreutils}/bin/tail -n 200 "$qemu_log" >&2 || true
    write_missing_validation_json "VM completed without guest validation.json; inspect qemu.log and qemu-wrapper.log"
  fi

  exit 0
''
