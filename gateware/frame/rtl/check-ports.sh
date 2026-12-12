#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the independent queue transition models and their assumptions.
set -eu
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-ports.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"
check() {
    model=$1
    shift
    cp "$here/../../../proofs/frame-join/$model.v" .
    coqc -q "$model.v"
    coqchk -silent "$model"
    for theorem do
        printf 'Require Import %s.\nPrint Assumptions %s.\n' "$model" "$theorem" > Audit.v
        coqc -q Audit.v > audit.log
        grep -qx 'Closed under the global context' audit.log || { cat audit.log >&2; exit 1; }
    done
}
check ReadCredits credit_history drained_iff_no_debt request_iff_room reset_clears_validity
check RingCursor cursor_history legal_commit hardware_gap candidate_fits
check AbortWords abort_history clear_erases_prefix fired_once pair_fits
"$here/check-position-read.sh"
