#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check resolved RC workflow steps with controlled Nix runner outcomes."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


# Flake app, guest timeout, host timeout, report path.
TARGETS = {
    "kmod-xfstests-smoke": ("kmod-xfstests-smoke", "1800", "7200s", "kmod-xfstests-smoke/now/qemu.log"),
    "fuse": ("fuse-xfstests-validation", "", "14400s", "validation.json"),
    "kmod-smoke": ("kmod-xfstests-smoke", "3600", "14400s", "kmod-xfstests-smoke/now/qemu.log"),
    "k7-vfs": ("k7-vfs-xfstests-validation", "", "14400s", "validation.json"),
    "host-probe": ("rdma-probe", "", "10800s", "summary.env"),
    "qemu-two-node": ("qemu-rdma-two-node-nixos", "", "10800s", "summary.env"),
}
REPO = Path(__file__).resolve().parents[2]
JOBS = {"qemu": "name", "xfstests": "target", "rdma": "name"}
SCRATCH_EXPR = "${{ steps.scratch.outputs.dir }}"
GUARDED = "${{ always() && steps.scratch.outputs.dir != '' }}"


def shell(body, env):
    subprocess.run(["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", body],
                   cwd=REPO, env=env, check=True, timeout=15)


def path_from_action(upload, scratch):
    return Path(upload["with"]["path"].replace(SCRATCH_EXPR, str(scratch)))


def test_runtime(workflow, temp):
    tools = temp / "bin"
    tools.mkdir()
    timeout = tools / "timeout"
    timeout.write_text('''#!/bin/bash
set -eu
[[ "$1" == --foreground && "$2" == "$EXPECTED_TIMEOUT" ]]
shift 2
exec "$@"
''')
    timeout.chmod(0o755)
    nix = tools / "nix"
    nix.write_text('''#!/bin/bash
set -eu
[[ "$1" == run && "$2" == ".#$EXPECTED_APP" && "$3" == -- && $# -eq 5 ]]
if [[ "$EXPECTED_APP" == kmod-xfstests-smoke ]]; then
  [[ "$4" == --timeout && "$5" == "$GUEST_TIMEOUT" ]]
  [[ "$TIDEFS_KMOD_XFSTESTS_TMPDIR" == "$SCRATCH/work" ]]
  [[ "$TIDEFS_OUTPUT_ROOT" == "$SCRATCH/reports" ]]
else
  case "$EXPECTED_APP" in
    fuse-xfstests-validation)
      [[ "$TIDEFS_FUSE_XFSTESTS_TMPDIR" == "$SCRATCH/work" ]]
      ;;
    k7-vfs-xfstests-validation)
      [[ "$TIDEFS_K7_TFS_XFSTESTS_TMPDIR" == "$SCRATCH/work" ]]
      ;;
  esac
  if [[ "$EXPECTED_REPORT" == validation.json ]]; then
    [[ "$4" == --output && "$5" == "$SCRATCH/reports/validation.json" ]]
  else
    [[ "$4" == --validation-dir && "$5" == "$SCRATCH/reports" ]]
  fi
fi
mkdir "$SCRATCH/work"
printf 'not a report\\n' > "$SCRATCH/work/raw-disk"
if [[ "$EMIT" == yes ]]; then
  file="$SCRATCH/reports/$EXPECTED_REPORT"
  mkdir -p "$(dirname "$file")"
  printf '%s\\n' "$TARGET" > "$file"
fi
exit "$EXPECTED_EXIT"
''')
    nix.chmod(0o755)
    runner = temp / "runner space"
    runner.mkdir()
    env = dict(os.environ, RUNNER_TEMP=str(runner), PATH=f"{tools}:{os.environ['PATH']}")
    env.pop("BASH_ENV", None)
    tested = set()
    for job, field in JOBS.items():
        data = workflow["jobs"][job]
        steps = data["steps"]
        prepare, run, upload, cleanup = steps[-4:]
        assert prepare["id"] == "scratch" and "Host preflight" == steps[-5]["name"]
        assert run["env"] == {"TARGET": "${{ matrix." + field + " }}", "SCRATCH": SCRATCH_EXPR}
        assert upload["if"] == cleanup["if"] == GUARDED
        assert upload["with"]["path"] == SCRATCH_EXPR + "/reports/"
        assert upload["with"]["if-no-files-found"] == "ignore"
        assert upload["with"]["name"].endswith("-${{ github.run_attempt }}")
        assert cleanup["env"]["SCRATCH"] == SCRATCH_EXPR
        for row in data["strategy"]["matrix"]["include"]:
            target = row[field]
            tested.add(target)
            app, guest_timeout, timeout_seconds, report = TARGETS[target]
            scratches = []
            for label, emit, status in [("previous", "yes", 0), ("early-fail", "no", 2), ("reported-fail", "yes", 1)]:
                output = temp / f"{job}-{target}-{label}.output"
                shell(prepare["run"], dict(env, GITHUB_OUTPUT=str(output)))
                key, raw = output.read_text().strip().split("=", 1)
                scratch = Path(raw)
                assert key == "dir" and scratch.parent == runner and scratch not in scratches
                scratches.append(scratch)
                run_env = dict(env, TARGET=target, SCRATCH=raw, EXPECTED_APP=app, EMIT=emit,
                               GUEST_TIMEOUT=guest_timeout, EXPECTED_TIMEOUT=timeout_seconds,
                               EXPECTED_REPORT=report, EXPECTED_EXIT=str(status))
                proc = subprocess.run(["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", run["run"]],
                                      cwd=REPO, env=run_env, timeout=15)
                assert proc.returncode == status, (target, label, proc.returncode)
                artifacts = path_from_action(upload, scratch)
                files = sorted(str(f.relative_to(artifacts)) for f in artifacts.rglob("*") if f.is_file())
                assert files == ([report] if emit == "yes" else []), (target, label, files)
                if emit == "yes":
                    assert (artifacts / report).read_text() == target + "\n"
                if label != "previous":
                    shell(cleanup["run"], run_env)
                    assert not scratch.exists()
                assert (path_from_action(upload, scratches[0]) / report).is_file()
            shell(cleanup["run"], dict(env, SCRATCH=str(scratches[0])))
            assert not scratches[0].exists()
            print(f"{target}: success, early failure, reported failure and cleanup", flush=True)
    assert tested == set(TARGETS)


def test_index(workflow, temp):
    # Use jq itself. Only the Nix dev-shell launcher is replaced.
    tools = temp / "index-bin"
    tools.mkdir()
    nix = tools / "nix"
    nix.write_text('''#!/bin/bash
set -eu
[[ "$1" == develop && "$2" == .#ci && "$3" == --command && "$4" == jq ]]
shift 3
exec "$@"
''')
    nix.chmod(0o755)
    job = workflow["jobs"]["candidate-evidence-index"]
    upload = job["steps"][-1]["with"]
    assert upload["name"] == "release-candidate-evidence-index" and upload["overwrite"] is True
    rust = workflow["jobs"]["rust-smoke"]
    summary, rust_upload, _ = rust["steps"][-3:]
    assert rust["outputs"]["summary_artifact"] == rust_upload["with"]["name"] == "${{ steps.summary.outputs.artifact }}"
    summary_output = temp / "rust-summary.output"
    shell(summary["run"], dict(os.environ, GITHUB_RUN_ATTEMPT="1", GITHUB_OUTPUT=str(summary_output)))
    rust_summary = summary_output.read_text().strip().removeprefix("artifact=")
    assert rust_summary == "release-candidate-rust-summary-1"
    for profile, attempt in [("smoke", "1"), ("full", "2")]:
        env = dict(os.environ, PATH=f"{tools}:{os.environ['PATH']}", PROFILE=profile,
                   RUST_SMOKE_RESULT="success", NIX_RESULT="success", QEMU_RESULT="failure",
                   RUST_SUMMARY_ARTIFACT=rust_summary,
                   NIX_BUNDLE_ARTIFACT="release-candidate-offline-unsigned-1",
                   XFSTESTS_RESULT="skipped" if profile == "smoke" else "success",
                   RDMA_RESULT="skipped" if profile == "smoke" else "failure",
                   GITHUB_WORKFLOW="Release Candidate", GITHUB_RUN_ID="42", GITHUB_RUN_ATTEMPT=attempt,
                   GITHUB_SERVER_URL="https://example.invalid", GITHUB_REPOSITORY="tidefs/tidefs",
                   GITHUB_REF="refs/heads/master", GITHUB_REF_NAME="master", GITHUB_SHA="a" * 40)
        env.pop("BASH_ENV", None)
        subprocess.run(["bash", "--noprofile", "--norc", "-euo", "pipefail", "-c", job["steps"][-2]["run"]],
                       cwd=temp, env=env, check=True, timeout=15)
        index = json.loads((temp / upload["path"]).read_text())
        assert index["workflow"]["run_attempt"] == attempt
        assert index["claim_boundary"]["product_readiness"] == "not_claimed"
        lanes = {lane["id"]: lane for lane in index["lanes"]}
        assert lanes["nix"]["artifacts"][0]["name"] == "release-candidate-offline-unsigned-1"
        assert lanes["rust-smoke"]["artifacts"][0]["name"] == rust_summary
        assert lanes["qemu"]["status"] == "failed"
        assert lanes["xfstests"]["status"] == ("skipped_by_profile" if profile == "smoke" else "run")
        assert lanes["rdma"]["status"] == ("skipped_by_profile" if profile == "smoke" else "failed")
        for name, field in JOBS.items():
            action = workflow["jobs"][name]["steps"][-2]["with"]
            expected = lanes[name]["artifacts"]
            matrix = lanes[name]["matrix_jobs"]
            assert len(expected) == len(matrix)
            for entry, info in zip(expected, matrix):
                target = info[field]
                artifact_name = action["name"].replace("${{ matrix." + field + " }}", target)
                artifact_name = artifact_name.replace("${{ github.run_attempt }}", attempt)
                assert entry["name"] == info["artifact_name"] == artifact_name
                patterns = entry["expected_path_patterns"]
                assert patterns == info["expected_artifact_path_patterns"]
                assert all(not Path(pattern).is_absolute() for pattern in patterns)
                report = TARGETS[target][3]
                assert any(Path(report).match(pattern) for pattern in patterns), (report, patterns)
        print(f"{profile} index: current-attempt runtime artifacts and unchanged readiness boundary", flush=True)


with tempfile.TemporaryDirectory(prefix="tidefs-rc-evidence-") as temp:
    workflow = json.load(sys.stdin)
    test_runtime(workflow, Path(temp))
    if "--runtime-only" not in sys.argv[1:]:
        test_index(workflow, Path(temp))
