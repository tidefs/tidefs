#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Write canonical manifest bytes for a TideFS offline transfer.
set -euo pipefail
[ "$#" = 2 ] || exit 2
[[ "$2" =~ ^[0-9a-f]{40}$ ]] || exit 2
export LC_ALL=C
cd -- "$1"
printf 'TideFS offline transfer v1\nrevision %s\n' "$2"
sha256sum output-paths.txt closure.json transfer.nix-export.zst
