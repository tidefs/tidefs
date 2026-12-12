# TideFS: kernel VFS xfstests validation in a NixOS VM.
#
# This wrapper keeps the historical CLI name but delegates validation to a
# generated NixOS VM runner. Nix realizes the VM closure and scripts only; the
# wrapper launches QEMU outside the Nix build sandbox so /dev/kvm and all kernel
# runtime state belong to the disposable guest boundary, not the Nix builder or
# local host kernel.
{
  pkgs,
  linuxKernelStable,
  tidefsPackage,
  xfstests,
  tidefsPosixVfsKmod ? null,
}:

let
  nixosTestTemplate = ./k7-vfs-xfstests-nixos-test.nix;

  script = pkgs.writeShellScriptBin "tidefs-k7-vfs-xfstests-validation" ''
    set -euo pipefail

    DEFAULT_TESTS="generic/001 generic/002 generic/003 generic/004 generic/005 generic/006 generic/007 generic/008 generic/009 generic/010 generic/011 generic/012 generic/013"
    TIMEOUT_SEC="''${TIDEFS_K7_TFS_XFSTESTS_TIMEOUT:-1800}"
    PER_TEST_TIMEOUT_SEC="''${TIDEFS_K7_TFS_XFSTESTS_PER_TEST_TIMEOUT:-180}"
    DISK_SIZE_MB="''${TIDEFS_K7_TFS_XFSTESTS_DISK_SIZE_MB:-2048}"
    REQUIRE_KVM="''${TIDEFS_K7_TFS_XFSTESTS_REQUIRE_KVM:-1}"
    ISOLATE_ROWS="''${TIDEFS_K7_TFS_XFSTESTS_ISOLATE_ROWS:-0}"
    REQUIRE_ALL_PASS=0
    TMPDIR_ROOT="''${TIDEFS_K7_TFS_XFSTESTS_TMPDIR:-/tmp/tidefs-k7-vfs-xfstests-validation}"

    usage() {
      cat <<EOF
Usage: tidefs-k7-vfs-xfstests-validation [--timeout SECONDS] [--per-test-timeout SECONDS]
       [--disk-size-mb MB] [--keep-tmp] [--isolate-rows] [--module PATH]
       [--tests "generic/001 ..."|"generic/001-013"] [--output JSON] [--require-all-pass]

Run real upstream xfstests-check inside a NixOS VM booted with the pinned Linux kernel and a
loaded tidefs_posix_vfs.ko. Nix builds the runner artifacts, then QEMU starts
outside the Nix build sandbox. The requested xfstests rows are written in
JSON validation with pass/product-fail/harness-fail/environment-refusal/skip/
unsupported/deferred classification.

Options:
  --module PATH              tidefs_posix_vfs.ko built for the pinned stable Linux guest
                             (default: Nix-built module matching this VM kernel)
  --tests "T1 T2 ..."        Qualified group/number rows, same-group numeric ranges,
                             or named tidefs/probe rows
                             (default: generic/001-generic/013 smoke subset)
  --timeout SECONDS          Artifact realization and VM runtime timeout
                             (default: $TIMEOUT_SEC)
  --per-test-timeout SECONDS Per xfstests row timeout in the guest
                             (default: $PER_TEST_TIMEOUT_SEC)
  --disk-size-mb MB          Empty TideFS pool disk size (default: $DISK_SIZE_MB)
  --output PATH              Copy validation JSON to PATH
  --keep-tmp                 Keep wrapper temp directory
  --require-all-pass         Return nonzero unless every selected row passed and
                             no infrastructure failure or refusal was reported
  --isolate-rows             Boot one fresh QEMU VM per requested xfstests row,
                             then merge row validation into one output JSON
  --help, -h                 Show this message

Exit codes:
  0   No product, harness, or environment failures were recorded
  1   One or more product or harness failures were recorded
  2   Argument or environment refusal before a complete run
EOF
    }

    KEEP_TMP=0
    TEST_LIST="$DEFAULT_TESTS"
    AUTO_KO_PATH="${if tidefsPosixVfsKmod == null then "" else "${tidefsPosixVfsKmod}/tidefs_posix_vfs.ko"}"
    KO_PATH_ARG="''${TIDEFS_K7_TFS_XFSTESTS_MODULE:-}"
    JSON_OUT=""

    while [ "$#" -gt 0 ]; do
      case "$1" in
        --timeout) TIMEOUT_SEC="$2"; shift 2 ;;
        --per-test-timeout) PER_TEST_TIMEOUT_SEC="$2"; shift 2 ;;
        --disk-size-mb) DISK_SIZE_MB="$2"; shift 2 ;;
        --keep-tmp) KEEP_TMP=1; shift ;;
        --require-all-pass) REQUIRE_ALL_PASS=1; shift ;;
        --tests) TEST_LIST="$2"; shift 2 ;;
        --module) KO_PATH_ARG="$2"; shift 2 ;;
        --output) JSON_OUT="$2"; shift 2 ;;
        --isolate-rows) ISOLATE_ROWS=1; shift ;;
        --help|-h) usage; exit 0 ;;
        *) echo "ERROR: unknown option: $1" >&2; usage >&2; exit 2 ;;
      esac
    done

    numeric_re='^[0-9]+$'
    for value_name in TIMEOUT_SEC PER_TEST_TIMEOUT_SEC DISK_SIZE_MB; do
      value="''${!value_name}"
      if ! [[ "$value" =~ $numeric_re ]]; then
        echo "ERROR: $value_name must be numeric, got: $value" >&2
        exit 2
      fi
    done
    case "$ISOLATE_ROWS" in
      0|1) ;;
      *) echo "ERROR: TIDEFS_K7_TFS_XFSTESTS_ISOLATE_ROWS must be 0 or 1, got: $ISOLATE_ROWS" >&2; exit 2 ;;
    esac

    JSON_DIR=""
    if [ -n "$JSON_OUT" ]; then
      JSON_DIR="$(${pkgs.coreutils}/bin/dirname "$JSON_OUT")"
      mkdir -p "$JSON_DIR"
    fi
    # Never read guest evidence from the publication directory, even on retry.
    mkdir -p "$TMPDIR_ROOT"
    RUN_DIR="$(${pkgs.coreutils}/bin/mktemp -d "$TMPDIR_ROOT/run.XXXXXXXXXX")"
    VALIDATION_DIR="$RUN_DIR/validation"
    RUN_COMPLETE=0
    publish_report() {
      local artifacts="$VALIDATION_DIR/tidefs-validation"
      if [ -n "$JSON_OUT" ]; then
        cp -a "$artifacts"/. "$JSON_DIR"/ || return 1
        cp "$artifacts/validation.json" "$JSON_OUT" || return 1
      fi
      RUN_COMPLETE=1
      echo "Validation JSON: ''${JSON_OUT:-$artifacts/validation.json}"
    }
    cleanup() {
      local rc=$?
      # An unexpected error can leave raw progress. Retain the workspace for
      # diagnosis rather than copying an unsealed report to the output path.
      if [ "$KEEP_TMP" -eq 1 ] || [ -z "$JSON_OUT" ] ||
          { [ "$RUN_COMPLETE" -eq 0 ] && [ -d "$VALIDATION_DIR/tidefs-validation" ]; }; then
        echo "Keeping temp directory: $RUN_DIR"
      else
        rm -rf "$RUN_DIR"
      fi
      exit "$rc"
    }
    trap cleanup EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM

    REPO_ROOT="''${TIDEFS_REPO_ROOT:-}"
    if [ -z "$REPO_ROOT" ]; then
      REPO_ROOT="$(${pkgs.git}/bin/git -C "$PWD" rev-parse --show-toplevel 2>/dev/null || pwd)"
    fi
    REPO_ROOT="$(${pkgs.coreutils}/bin/realpath "$REPO_ROOT")"

    TESTS_JSON="$RUN_DIR/tests.json"
    ${pkgs.python3}/bin/python3 ${./k7-report}/k7_selection.py expand "$TEST_LIST" > "$RUN_DIR/tests.list"
    ${pkgs.jq}/bin/jq -R -s -c 'split("\n") | map(select(length > 0))' \
      < "$RUN_DIR/tests.list" > "$TESTS_JSON"

    write_refusal_json() {
      local reason="$1"
      local out="$2"
      if [ -z "$out" ]; then
        return 0
      fi
      mkdir -p "$(${pkgs.coreutils}/bin/dirname "$out")"
      ${pkgs.jq}/bin/jq -n \
        --slurpfile tests "$TESTS_JSON" \
        --arg reason "$reason" \
        '{
          test: "tidefs-k7-vfs-xfstests-validation",
          version: 4,
          harness: "nixos-vm-outside-nix-sandbox-upstream-xfstests",
          scope: "kernel-vfs-pinned-linux",
          execution_boundary: "qemu-launched-outside-nix-build-sandbox",
          local_host_kernel_used: false,
          requested_tests: $tests[0],
          results: ($tests[0] | map({
            name: .,
            status: "environment-refusal",
            tier: "QemuGuest",
            failure_class: "EnvironmentRefusal",
            output: $reason
          })),
          passed: 0,
          product_failures: 0,
          harness_failures: 0,
          environment_refusals: ($tests[0] | length),
          skipped: 0,
          unsupported: 0,
          deferred: 0,
          failed: 0,
          requested_result_count: ($tests[0] | length),
          infrastructure_result_count: 0,
          infrastructure_passed: 0,
          infrastructure_product_failures: 0,
          infrastructure_harness_failures: 0,
          infrastructure_environment_refusals: 0,
          infrastructure_skipped: 0,
          infrastructure_unsupported: 0,
          infrastructure_deferred: 0
        }' > "$out"
    }

    write_vm_runner_failure_json() {
      local runner_rc="$1"
      local reason="$2"
      local validation_json="$VALIDATION_DIR/tidefs-validation/validation.json"

      if [ -f "$validation_json" ]; then
        return 0
      fi
      mkdir -p "$VALIDATION_DIR/tidefs-validation"
      ${pkgs.jq}/bin/jq -n \
        --slurpfile tests "$TESTS_JSON" \
        --argjson runner_rc "$runner_rc" \
        --arg reason "$reason" \
        '{
          test: "tidefs-k7-vfs-xfstests-validation",
          version: 4,
          harness: "nixos-vm-outside-nix-sandbox-upstream-xfstests",
          scope: "kernel-vfs-pinned-linux",
          execution_boundary: "qemu-launched-outside-nix-build-sandbox",
          local_host_kernel_used: false,
          requested_tests: $tests[0],
          results: ([{
            name: "qemu_runner",
            status: "harness-fail",
            tier: "QemuGuest",
            failure_class: "MissingGuestValidation",
            output: ($reason + " (runner_rc=" + ($runner_rc|tostring) + ")")
          }] + ($tests[0] | map({
            name: .,
            status: "harness-fail",
            tier: "MountedKernelVfs",
            failure_class: "MissingGuestValidation",
            output: ($reason + " (runner_rc=" + ($runner_rc|tostring) + ")")
          }))),
          passed: 0,
          product_failures: 0,
          harness_failures: ($tests[0] | length),
          environment_refusals: 0,
          skipped: 0,
          unsupported: 0,
          deferred: 0,
          failed: ($tests[0] | length),
          requested_result_count: ($tests[0] | length),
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

    write_pre_guest_failure_json() {
      local tests_json="$1"
      local validation_json="$2"
      local rc="$3"
      local failure_class="$4"
      local marker_name="$5"
      local reason="$6"
      local build_log_rel="$7"

      if [ -f "$validation_json" ]; then
        return 0
      fi
      mkdir -p "$(${pkgs.coreutils}/bin/dirname "$validation_json")"
      ${pkgs.jq}/bin/jq -n \
        --slurpfile tests "$tests_json" \
        --arg rc "$rc" \
        --arg failure_class "$failure_class" \
        --arg marker_name "$marker_name" \
        --arg reason "$reason" \
        --arg build_log_rel "$build_log_rel" \
        '{
          test: "tidefs-k7-vfs-xfstests-validation",
          version: 4,
          harness: "nixos-vm-outside-nix-sandbox-upstream-xfstests",
          scope: "kernel-vfs-pinned-linux",
          execution_boundary: "qemu-launched-outside-nix-build-sandbox",
          local_host_kernel_used: false,
          requested_tests: $tests[0],
          results: ([{
            name: $marker_name,
            status: "harness-fail",
            tier: "QemuGuest",
            failure_class: $failure_class,
            output: ($reason + " (rc=" + $rc + ")"),
            log_path: $build_log_rel
          }] + ($tests[0] | map({
            name: .,
            status: "harness-fail",
            tier: "QemuGuest",
            failure_class: $failure_class,
            output: ($reason + " (rc=" + $rc + ")"),
            log_path: $build_log_rel
          }))),
          passed: 0,
          product_failures: 0,
          harness_failures: ($tests[0] | length),
          environment_refusals: 0,
          skipped: 0,
          unsupported: 0,
          deferred: 0,
          failed: ($tests[0] | length),
          requested_result_count: ($tests[0] | length),
          infrastructure_result_count: 1,
          infrastructure_passed: 0,
          infrastructure_product_failures: 0,
          infrastructure_harness_failures: 1,
          infrastructure_environment_refusals: 0,
          infrastructure_skipped: 0,
          infrastructure_unsupported: 0,
          infrastructure_deferred: 0,
          artifacts: {
            qemu: "qemu.log",
            qemu_wrapper: "qemu-wrapper.log",
            nix_vm_build: $build_log_rel
          }
        }' > "$validation_json"
    }

    VM_RUNNER_PID=""
    interrupt_run() {
      local rc="$1"
      local signal_name="$2"
      trap "" HUP INT TERM
      if [ "$RUN_COMPLETE" -eq 1 ]; then exit "$rc"; fi
      if [ -n "$VM_RUNNER_PID" ]; then
        kill -TERM "$VM_RUNNER_PID" 2>/dev/null || true
        wait "$VM_RUNNER_PID" 2>/dev/null || true
        VM_RUNNER_PID=""
      fi
      # Only indexed isolated rows came back from their assigned VM. Rebuild
      # even if a signal arrived between the index append and aggregation.
      if [ "$ISOLATE_ROWS" -eq 1 ] && [ -f "$RUN_DIR/isolated-rows.tsv" ]; then
        aggregate_isolated_rows || exit "$rc"
      fi
      mkdir -p "$VALIDATION_DIR/tidefs-validation" || exit "$rc"
      ${pkgs.python3}/bin/python3 ${./k7-report}/k7_report.py "$TESTS_JSON" \
        "$VALIDATION_DIR/tidefs-validation/validation.json" --host-signal "$signal_name" || exit "$rc"
      publish_report || echo "ERROR: interrupted report publication failed" >&2
      exit "$rc"
    }
    trap 'interrupt_run 129 HUP' HUP
    trap 'interrupt_run 130 INT' INT
    trap 'interrupt_run 143 TERM' TERM

    REPO_SOURCE_ROOT="$REPO_ROOT"
    REPO_SOURCE_SNAPSHOT_DIR="$RUN_DIR/repo-source"
    mkdir -p "$REPO_SOURCE_SNAPSHOT_DIR"
    if ! (
      cd "$REPO_ROOT"
      ${pkgs.gnutar}/bin/tar \
        --exclude=.git \
        --exclude=.direnv \
        --exclude=target \
        --exclude=result \
        --exclude='result-*' \
        --exclude='validation/runs' \
        -cf - .
    ) | ${pkgs.gnutar}/bin/tar -C "$REPO_SOURCE_SNAPSHOT_DIR" -xf -; then
      reason="failed to snapshot TideFS source tree before validation"
      echo "ERROR: $reason" >&2
      write_refusal_json "$reason" "$JSON_OUT"
      exit 2
    fi
    REPO_SOURCE_ROOT="$(${pkgs.nix}/bin/nix store add-path --name tidefs-validation-source "$REPO_SOURCE_SNAPSHOT_DIR")"

    if [ "$REQUIRE_KVM" = "1" ] && [ ! -e /dev/kvm ]; then
      reason="/dev/kvm not available; set TIDEFS_K7_TFS_XFSTESTS_REQUIRE_KVM=0 to allow software QEMU"
      echo "ENVIRONMENT-REFUSAL: $reason" >&2
      write_refusal_json "$reason" "$JSON_OUT"
      exit 2
    fi

    if [ -z "$KO_PATH_ARG" ] && [ -n "$AUTO_KO_PATH" ]; then
      KO_PATH_ARG="$AUTO_KO_PATH"
    fi

    if [ -z "$KO_PATH_ARG" ]; then
      reason="--module PATH is required; build tidefs_posix_vfs.ko for the pinned stable Linux guest before running xfstests"
      echo "ERROR: $reason" >&2
      write_refusal_json "$reason" "$JSON_OUT"
      exit 2
    fi
    if [ ! -f "$KO_PATH_ARG" ]; then
      reason="module file does not exist: $KO_PATH_ARG"
      echo "ERROR: $reason" >&2
      write_refusal_json "$reason" "$JSON_OUT"
      exit 2
    fi
    KO_PATH="$(${pkgs.coreutils}/bin/realpath "$KO_PATH_ARG")"
    MODULE_STORE="$(nix store add-file "$KO_PATH")"
    MODULE_NIX_EXPR="$MODULE_STORE"
    HOST_SYSTEM="${pkgs.stdenv.hostPlatform.system}"

    echo "=== TideFS Kernel VFS xfstests Validation (NixOS) ==="
    echo "  Repo:       $REPO_ROOT"
    echo "  Source:     $REPO_SOURCE_ROOT"
    echo "  Kernel:     ${linuxKernelStable.version}"
    echo "  Module:     $KO_PATH"
    echo "  xfstests:   upstream xfstests-check from generated NixOS VM"
    echo "  Boundary:   QEMU launched outside Nix build sandbox"
    echo "  Tests:      $TEST_LIST"
    echo "  Timeout:    ''${TIMEOUT_SEC}s overall, ''${PER_TEST_TIMEOUT_SEC}s per test"
    echo "  Disk:       ''${DISK_SIZE_MB} MiB"
    echo "  Isolation:  ''${ISOLATE_ROWS}"
    echo ""

    # shellcheck disable=SC2206
    NIX_BUILD_ARGS=( ''${TIDEFS_K7_TFS_XFSTESTS_NIX_ARGS:---max-jobs 2 --cores 4} )

    build_vm_runner() {
      local tests_json="$1"
      local vm_timeout_sec="$2"
      local tests_store
      local expr
      tests_store="$(nix store add-file "$tests_json")"
      expr="import ${nixosTestTemplate} { system = \"$HOST_SYSTEM\"; repoRoot = \"$REPO_SOURCE_ROOT\"; modulePath = $MODULE_NIX_EXPR; testsJson = $tests_store; timeoutSec = $vm_timeout_sec; perTestTimeoutSec = $PER_TEST_TIMEOUT_SEC; diskSizeMb = $DISK_SIZE_MB; }"
      ${pkgs.coreutils}/bin/timeout "$vm_timeout_sec" \
        nix build --impure --no-link --print-out-paths \
        "''${NIX_BUILD_ARGS[@]}" --expr "$expr"
    }

    run_vm_runner() {
      local result_path="$1"
      local shared_dir="$2"
      local rc=0
      mkdir -p "$shared_dir" || return 1
      "$result_path/bin/tidefs-k7-vfs-xfstests-vm-runner" --shared-dir "$shared_dir" &
      VM_RUNNER_PID=$!
      wait "$VM_RUNNER_PID" || rc=$?
      VM_RUNNER_PID=""
      return "$rc"
    }

    finish_guest_report() {
      local selection="$1" report="$2/tidefs-validation/validation.json"
      if [ -f "$report" ]; then
        ${pkgs.python3}/bin/python3 ${./k7-report}/k7_report.py "$selection" "$report" --runner-exit "$3"
      fi
    }

    aggregate_isolated_rows() {
      PYTHONPATH=${./k7-report} ${pkgs.python3}/bin/python3 - "$TESTS_JSON" "$VALIDATION_DIR/tidefs-validation" "$RUN_DIR/isolated-rows.tsv" <<'PY'
import json
import os
import sys
from k7_report import count_rows

tests_json, artifact_root, rows_tsv = sys.argv[1:4]
with open(tests_json, "r", encoding="utf-8") as fh:
    requested = json.load(fh)

rows = []
if os.path.exists(rows_tsv):
    with open(rows_tsv, "r", encoding="utf-8") as fh:
        for line in fh:
            parts = line.rstrip("\n").split("\t")
            if len(parts) >= 3:
                rows.append((parts[0], parts[1], parts[2]))

results = []
row_artifacts = {}
kernel_versions = []

for test_name, case_name, row_rc in rows:
    row_rel = os.path.join("rows", case_name)
    row_dir = os.path.join(artifact_root, row_rel)
    row_json_path = os.path.join(row_dir, "validation.json")
    row_artifacts[test_name] = row_rel

    try:
        with open(row_json_path, "r", encoding="utf-8", errors="replace") as fh:
            row_validation = json.load(fh)
    except FileNotFoundError:
        results.append({
            "name": test_name,
            "status": "harness-fail",
            "tier": "QemuGuest",
            "failure_class": "MissingIsolatedRowValidation",
            "output": f"isolated row VM exited with rc={row_rc} without validation.json",
            "isolated_row": test_name,
            "log_path": row_rel,
        })
        continue

    kernel_version = row_validation.get("kernel_version")
    if kernel_version and kernel_version not in kernel_versions:
        kernel_versions.append(kernel_version)

    for row in row_validation.get("results", []):
        entry = dict(row)
        original_name = str(entry.get("name", "unnamed"))
        if original_name != test_name:
            entry["name"] = f"{test_name}::{original_name}"
        if entry.get("log_path"):
            entry["log_path"] = os.path.join(row_rel, entry["log_path"])
        entry["isolated_row"] = test_name
        results.append(entry)

validation = {
    "test": "tidefs-k7-vfs-xfstests-validation",
    "version": 4,
    "harness": "nixos-vm-outside-nix-sandbox-upstream-xfstests",
    "scope": "kernel-vfs-pinned-linux",
    "requested_tests": requested,
    "execution_boundary": "qemu-launched-outside-nix-build-sandbox",
    "local_host_kernel_used": False,
    "row_isolation": "fresh-qemu-per-xfstest",
    "kernel_versions": kernel_versions,
    "results": results,
}
count_rows(validation)
validation["artifacts"] = {
    "row_index": "isolated-rows.tsv",
    "rows": row_artifacts,
}

os.makedirs(artifact_root, exist_ok=True)
with open(os.path.join(artifact_root, "isolated-rows.tsv"), "w", encoding="utf-8") as out:
    for test_name, case_name, row_rc in rows:
        out.write(f"{test_name}\t{case_name}\t{row_rc}\n")
tmp = os.path.join(artifact_root, "validation.json.tmp")
with open(tmp, "w", encoding="utf-8") as out:
    json.dump(validation, out, indent=2, sort_keys=True)
    out.write("\n")
os.replace(tmp, os.path.join(artifact_root, "validation.json"))
PY
    }

    mkdir -p "$VALIDATION_DIR"
    if [ "$ISOLATE_ROWS" -eq 1 ]; then
      mkdir -p "$VALIDATION_DIR/tidefs-validation/rows"
      : > "$RUN_DIR/isolated-rows.tsv"
      ROW_VM_TIMEOUT_SEC="$((PER_TEST_TIMEOUT_SEC + 300))"
      if [ "$ROW_VM_TIMEOUT_SEC" -gt "$TIMEOUT_SEC" ]; then
        ROW_VM_TIMEOUT_SEC="$TIMEOUT_SEC"
      fi
      while IFS= read -r test_name; do
        [ -n "$test_name" ] || continue
        case_name="''${test_name//\//_}"
        row_tests_json="$RUN_DIR/tests-$case_name.json"
        ${pkgs.jq}/bin/jq -n --arg test "$test_name" '[$test]' > "$row_tests_json"
        row_shared="$VALIDATION_DIR/row-shared/$case_name"
        row_artifact_dir="$VALIDATION_DIR/tidefs-validation/rows/$case_name"
        row_build_log="$row_artifact_dir/nix-vm-build.log"

        echo "=== Isolated xfstests row: $test_name ==="
        mkdir -p "$row_artifact_dir"
        set +e
        row_result_path="$(build_vm_runner "$row_tests_json" "$ROW_VM_TIMEOUT_SEC" 2> "$row_build_log")"
        row_build_rc=$?
        set -e
        if [ "$row_build_rc" -ne 0 ]; then
          ${pkgs.coreutils}/bin/tail -n 120 "$row_build_log" >&2 || true
          write_pre_guest_failure_json "$row_tests_json" \
            "$row_artifact_dir/validation.json" \
            "$row_build_rc" \
            "NixVmArtifactBuildFailure" \
            "nix_vm_artifact_build" \
            "NixOS xfstests VM artifact build failed before QEMU launch" \
            "nix-vm-build.log"
          printf '%s\t%s\t%s\n' "$test_name" "$case_name" "$row_build_rc" >> "$RUN_DIR/isolated-rows.tsv"
          aggregate_isolated_rows
          continue
        fi
        set +e
        run_vm_runner "$row_result_path" "$row_shared"
        row_rc=$?
        set -e
        finish_guest_report "$row_tests_json" "$row_shared" "$row_rc"
        if [ -d "$row_shared/tidefs-validation" ]; then
          cp -a "$row_shared/tidefs-validation"/. "$row_artifact_dir"/
        fi
        printf '%s\t%s\t%s\n' "$test_name" "$case_name" "$row_rc" >> "$RUN_DIR/isolated-rows.tsv"
        aggregate_isolated_rows
      done < "$RUN_DIR/tests.list"
    else
      BUILD_LOG="$VALIDATION_DIR/tidefs-validation/nix-vm-build.log"
      mkdir -p "$VALIDATION_DIR/tidefs-validation"
      set +e
      RESULT_PATH="$(build_vm_runner "$TESTS_JSON" "$TIMEOUT_SEC" 2> "$BUILD_LOG")"
      build_rc=$?
      set -e
      if [ "$build_rc" -ne 0 ]; then
        ${pkgs.coreutils}/bin/tail -n 120 "$BUILD_LOG" >&2 || true
        write_pre_guest_failure_json "$TESTS_JSON" \
          "$VALIDATION_DIR/tidefs-validation/validation.json" \
          "$build_rc" \
          "NixVmArtifactBuildFailure" \
          "nix_vm_artifact_build" \
          "NixOS xfstests VM artifact build failed before QEMU launch" \
          "nix-vm-build.log"
      else
        set +e
        run_vm_runner "$RESULT_PATH" "$VALIDATION_DIR"
        vm_runner_rc=$?
        set -e
        finish_guest_report "$TESTS_JSON" "$VALIDATION_DIR" "$vm_runner_rc"
        if [ "$vm_runner_rc" -ne 0 ]; then
          write_vm_runner_failure_json "$vm_runner_rc" \
            "NixOS xfstests VM runner exited before producing guest validation"
        fi
      fi
    fi

    VALIDATION_JSON="$VALIDATION_DIR/tidefs-validation/validation.json"
    if [ ! -f "$VALIDATION_JSON" ]; then
      echo "ERROR: NixOS xfstests VM did not produce $VALIDATION_JSON" >&2
      write_vm_runner_failure_json 2 \
        "NixOS xfstests VM ended without a guest validation file"
    fi

    publish_report

    product_failures="$(${pkgs.jq}/bin/jq -r '.product_failures // 0' "$VALIDATION_JSON")"
    harness_failures="$(${pkgs.jq}/bin/jq -r '.harness_failures // 0' "$VALIDATION_JSON")"
    environment_refusals="$(${pkgs.jq}/bin/jq -r '.environment_refusals // 0' "$VALIDATION_JSON")"
    passed="$(${pkgs.jq}/bin/jq -r '.passed // 0' "$VALIDATION_JSON")"
    skipped="$(${pkgs.jq}/bin/jq -r '.skipped // 0' "$VALIDATION_JSON")"
    unsupported="$(${pkgs.jq}/bin/jq -r '.unsupported // 0' "$VALIDATION_JSON")"
    deferred="$(${pkgs.jq}/bin/jq -r '.deferred // 0' "$VALIDATION_JSON")"

    echo "Summary: pass=$passed product_fail=$product_failures harness_fail=$harness_failures env_refusal=$environment_refusals skip=$skipped unsupported=$unsupported deferred=$deferred"
    if [ "$environment_refusals" -gt 0 ]; then
      exit 2
    fi
    if [ "$product_failures" -gt 0 ] || [ "$harness_failures" -gt 0 ]; then
      exit 1
    fi
    # The report owner has accounted for missing/duplicate rows and recomputed
    # the counters. Compare to the host's selection, never just absence of FAIL.
    if [ "$REQUIRE_ALL_PASS" = 1 ] && ! ${pkgs.jq}/bin/jq -e --slurpfile selected "$TESTS_JSON" '
        .requested_tests == $selected[0] and ($selected[0] | length) > 0 and
        .passed == ($selected[0] | length) and .infrastructure_product_failures == 0 and
        .infrastructure_harness_failures == 0 and .infrastructure_environment_refusals == 0
      ' "$VALIDATION_JSON" >/dev/null; then
      echo "Required a pass from every selected row and a failure-free runner; see validation JSON." >&2
      exit 1
    fi
  '';
in
script
