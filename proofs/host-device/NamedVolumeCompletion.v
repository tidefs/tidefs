(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith.
Require Import CompletionErrno.

(* A valid request whose stored content cannot be authenticated has a backing
   failure, not a bad block range. The existing worker supplies the fallback
   when a typed backing error has no untranslated OS errno. *)
Local Open Scope Z_scope.
Inductive VolumeFailure := Range | Integrity | Capacity.
Definition volume_failure_completion failure :=
  match failure with
  | Range => -22
  | Integrity => raw_error None
  | Capacity => -28
  end.

Theorem volume_integrity_is_io_not_bad_range :
  volume_failure_completion Integrity = -5 /\
  volume_failure_completion Integrity <> volume_failure_completion Range /\
  volume_failure_completion Capacity = -28.
Proof. cbn; intuition discriminate. Qed.

Print Assumptions volume_integrity_is_io_not_bad_range.
