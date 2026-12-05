#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
src=$(cd "$(dirname "$0")" && pwd -P)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-delegation.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
cp "$src/Holder.v" "$src/Reservations.v" "$src/Extract.v" "$src/handoff.ml" "$tmp/"
cd "$tmp"
for m in Holder Reservations Extract; do coqc -q "$m.v"; done
coqchk -silent Reservations Holder
set -- return_permanent no_resurrection read_grant_cannot_write cannot_return_undrained no_competing_writer release_exact
printf 'Require Import Holder Reservations.\n' > Audit.v
for t in "$@"; do
  printf 'Print Assumptions %s.\n' "$t" >> Audit.v
  echo 'Closed under the global context' >> expected
done
coqc -q Audit.v > audit
diff -u expected audit
ocamlc -o handoff holder.mli holder.ml handoff.ml
./handoff
