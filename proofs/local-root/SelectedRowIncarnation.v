(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

Inductive kind := Filesystem | Volume | Snapshot.
Definition preserve_incarnation (k : kind) (old_stamp new_stamp : nat) (new_ref : bool) :=
  Nat.eqb old_stamp new_stamp || match k with Snapshot => new_ref | _ => false end.

Theorem filesystem_obligations_require_same_incarnation old_stamp new_stamp replaced :
  preserve_incarnation Filesystem old_stamp new_stamp replaced = true -> old_stamp = new_stamp.
Proof. unfold preserve_incarnation. rewrite orb_false_r. now apply Nat.eqb_eq. Qed.

Theorem changed_snapshot_stamp_requires_explicit_typed_replacement old_stamp new_stamp replaced :
  old_stamp <> new_stamp ->
  preserve_incarnation Snapshot old_stamp new_stamp replaced = true -> replaced = true.
Proof.
  intros H E. apply Nat.eqb_neq in H. unfold preserve_incarnation in E. now rewrite H in E.
Qed.

Print Assumptions filesystem_obligations_require_same_incarnation.
Print Assumptions changed_snapshot_stamp_requires_explicit_typed_replacement.
