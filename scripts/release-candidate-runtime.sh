#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail

case "$1" in
  prepare)
    scratch=$(mktemp -d "$RUNNER_TEMP/tidefs-rc-runtime.XXXXXXXX")
    printf 'dir=%s\n' "$scratch" >> "$GITHUB_OUTPUT"
    ;;
  run)
    target=$2
    scratch=$3
    if [[ ! -d "$scratch" ]]; then
      printf 'missing release candidate runtime scratch: %s\n' "$scratch" >&2
      exit 2
    fi
    reports=$scratch/reports
    case "$target" in
      kmod-xfstests-smoke)
        export TIDEFS_KMOD_XFSTESTS_TMPDIR="$scratch/work" TIDEFS_OUTPUT_ROOT="$reports"
        exec timeout --foreground 7200s nix run .#kmod-xfstests-smoke -- --timeout 1800
        ;;
      fuse)
        export TIDEFS_FUSE_XFSTESTS_TMPDIR="$scratch/work"
        exec timeout --foreground 14400s nix run .#fuse-xfstests-validation -- \
          --output "$reports/validation.json"
        ;;
      kmod-smoke)
        export TIDEFS_KMOD_XFSTESTS_TMPDIR="$scratch/work" TIDEFS_OUTPUT_ROOT="$reports"
        exec timeout --foreground 14400s nix run .#kmod-xfstests-smoke -- --timeout 3600
        ;;
      k7-vfs)
        export TIDEFS_K7_TFS_XFSTESTS_TMPDIR="$scratch/work"
        exec timeout --foreground 14400s nix run .#k7-vfs-xfstests-validation -- \
          --output "$reports/validation.json"
        ;;
      host-probe)
        exec timeout --foreground 10800s nix run .#rdma-probe -- --validation-dir "$reports"
        ;;
      qemu-two-node)
        exec timeout --foreground 10800s nix run .#qemu-rdma-two-node-nixos -- \
          --validation-dir "$reports"
        ;;
      *) printf 'unknown release candidate runtime target: %s\n' "$target" >&2; exit 2 ;;
    esac
    ;;
  *) printf 'expected prepare or run\n' >&2; exit 2 ;;
esac
