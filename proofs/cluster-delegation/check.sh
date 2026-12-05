#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
src=$(cd "$(dirname "$0")" && pwd -P)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-delegation.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
cp "$src/Holder.v" "$src/CountedHolder.v" "$src/Reservations.v" "$src/ReturnWire.v" "$src/EmitReturn.v" "$src/Extract.v" "$src/handoff.ml" "$tmp/"
cd "$tmp"
for m in Holder CountedHolder Reservations ReturnWire EmitReturn Extract; do coqc -q -output-directory . "$m.v"; done
coqchk -silent Reservations Holder CountedHolder ReturnWire
python3 "$src/return_record.py"
set -- return_permanent no_resurrection read_grant_cannot_write cannot_return_undrained no_competing_writer release_exact qualified_return_exact reachable_good begin_count finish_count ready_exact
printf 'Require Import Holder CountedHolder Reservations ReturnWire.\n' > Audit.v
for t in "$@"; do
  printf 'Print Assumptions %s.\n' "$t" >> Audit.v
  echo 'Closed under the global context' >> expected
done
coqc -q Audit.v > audit
diff -u expected audit
ocamlc -o handoff holder.mli holder.ml handoff.ml
./handoff
