#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Write canonical closure metadata from a local store, not from the producer.
set -euo pipefail
export LC_ALL=C NIX_REMOTE=local
nix --extra-experimental-features 'nix-command flakes' --option substituters '' \
    path-info --offline --recursive --json "$@" | python3 -c '
import json, sys
rows = json.load(sys.stdin)
if isinstance(rows, dict):
    rows = (dict(value, path=path) for path, value in rows.items())
print(json.dumps(sorted((r["path"], r["narHash"], r["narSize"], sorted(r["references"]))
                        for r in rows), indent=2))'
