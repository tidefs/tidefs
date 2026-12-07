#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
out=$(mktemp -d); trap 'rm -rf "$out"' EXIT
cp "$here"/RawAdmission.v "$here"/PackLayout.v "$here"/PackRetire.v "$out/"
cd "$out"
for unit in RawAdmission PackLayout PackRetire; do rocq compile -q -output-directory . "$unit.v"; done
rocq check -silent RawAdmission PackLayout PackRetire
check() {
  { printf '%s\n' '// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note';
    sed -n 's/^ *=[[:space:]]*"\([^"\\]*\)"$/\1/p' "$1.out"; } > guard.in
  test "$(wc -l < guard.in)" -eq 2
  cmp guard.in "$here/../../crates/$2"
}
check raw_veto_guard tidefs-block-kmod/src/raw_veto.in
check pack_cut_guard tidefs-local-member/src/pack_cut.in
check pack_unlink_guard tidefs-local-member/src/pack_unlink.in
