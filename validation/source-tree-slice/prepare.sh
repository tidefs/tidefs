#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Recreate the already measured Linux 7.0 selftests input, without extracting it.
set -euo pipefail
export LC_ALL=C
if [[ $# != 2 ]]; then
    echo 'Usage: prepare.sh LINUX_7_0_TAR PRIVATE_SCRATCH' >&2; exit 2
fi
archive=$(realpath -e -- "$1"); scratch=$(realpath -e -- "$2")
base=$(cd -- "$(dirname -- "$0")/../.." && pwd -P)
[[ -f $archive && -d $scratch && $scratch != "$base" && $scratch != "$base/"* ]]
[[ $(sha256sum "$archive" | cut -d' ' -f1) = 71767481d9ccac15ba209c5f082e2d4b1c144f99019acd2a5569f2599b86b349 ]]
umask 077; out=$(mktemp -d "$scratch/linux-selftests.XXXXXXXX")
python3 -I - "$archive" "$out/selftests.tar" <<'PY'
import sys
import tarfile
from collections import Counter
from pathlib import PurePosixPath

root = PurePosixPath('linux-7.0/tools/testing/selftests')
selected = {str(path) for path in (root, *root.parents) if path.parts}
seen = set()
counts = Counter()
length = 0
with tarfile.open(sys.argv[1], 'r:') as src, tarfile.open(sys.argv[2], 'x:', format=tarfile.PAX_FORMAT) as dst:
    for member in src:
        name = member.name
        if name not in selected and not name.startswith(str(root) + '/'):
            continue
        if name in seen:
            raise ValueError(f'duplicate member: {name}')
        seen.add(name)
        if member.isfile():
            counts['file'] += 1
            length += member.size
            with src.extractfile(member) as data:
                dst.addfile(member, data)
        elif member.isdir() or member.issym():
            counts['dir' if member.isdir() else 'link'] += 1
            dst.addfile(member)
        else:
            raise ValueError(f'unexpected member kind: {name}')
if counts != {'dir': 322, 'file': 4835, 'link': 41} or length != 25128021:
    raise ValueError(f'unexpected slice composition: {counts}, {length} bytes')
PY
[[ $(sha256sum "$out/selftests.tar" | cut -d' ' -f1) = a27d3e81042d451d4f4a0544ce661bec0aa36a73f0869b11f88d02b1ea7c8f4b ]]
python3 -I "$base/scripts/tidefs-source-tree-check.py" manifest "$out/selftests.tar" "$out/selftests.json" >&2
[[ $(sha256sum "$out/selftests.json" | cut -d' ' -f1) = f7f34cf9ae50d1fc823aab09fb6c6cb44fe83ede48ccd9d28af054c2388e4381 ]]
printf '%s\n' "$out"
