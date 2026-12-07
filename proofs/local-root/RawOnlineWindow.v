(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The selected layout changes only after both read-back selector writes.
   The range and retained lifetimes have already passed the checkpoint
   disjointness and retirement gates. This model does not cover I/O. *)
Inductive publication := Refused | Uncertain | Verified.
Definition selectable_credit (p : publication) (old new : nat) : nat :=
  match p with Refused => old | Uncertain => 0 | Verified => new end.
Definition enough (old new : nat) := Nat.leb old new.
Definition offered p old new :=
  if enough old new then selectable_credit p old new else selectable_credit Refused old new.

Theorem no_space_is_not_advertised_before_verified_commit p old new :
  p <> Verified -> offered p old new <= old.
Proof. unfold offered. destruct (enough old new); destruct p; simpl; lia || congruence. Qed.

Theorem attempted_cleaning_never_reduces_credit old new :
  old <= offered Verified old new.
Proof. unfold offered, enough. destruct (old <=? new) eqn:E; [now apply Nat.leb_le in E|apply Nat.le_refl]. Qed.
