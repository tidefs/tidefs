(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Close debt follows the materialization of a row, not its logical
   arrival time. Partitioning requires every charged row to be installed
   and forbids transfer of a buffer with an older close witness. *)
Definition subset (paid installed : nat -> bool) :=
  forall id, paid id = true -> installed id = true.
Definition covers epoch selected (installed : nat -> bool) id :=
  (epoch =? selected) && installed id.
Theorem all_forced_closers e f paid installed id :
  e = f -> subset paid installed -> paid id = true -> covers f e installed id = true.
Proof. intros E H P. subst f. unfold covers. rewrite Nat.eqb_refl, (H id P). reflexivity. Qed.
Theorem no_deferred_success e f installed id :
  installed id = false -> covers e f installed id = false.
Proof. intros D. unfold covers. rewrite D, andb_false_r. reflexivity. Qed.
Theorem materialized_buffer_cannot_move paid installed id :
  paid id = true -> installed id = false -> ~subset paid installed.
Proof. intros P D H. rewrite (H id P) in D. discriminate. Qed.
Theorem charge_conserved paid younger : (paid + younger) - paid = younger.
Proof. lia. Qed.
Print Assumptions all_forced_closers.
Print Assumptions no_deferred_success.
Print Assumptions materialized_buffer_cannot_move.
Print Assumptions charge_conserved.

(* The live fallback owns the original epoch, not whatever schedule a
   refused projection happens to leave behind. *)
Inductive projection := CleanRefusal | Issued | Uncertain.
Definition may_use_live_fallback (p : projection) (same_epoch restored : bool) :=
  match p with CleanRefusal => same_epoch && restored | _ => false end.
Theorem no_fallback_after_transfer e r : may_use_live_fallback Issued e r = false.
Proof. reflexivity. Qed.
Theorem refusal_without_restore_fences p e : may_use_live_fallback p e false = false.
Proof. destruct p,e; reflexivity. Qed.
Theorem refusal_cannot_change_epochs p r : may_use_live_fallback p false r = false.
Proof. destruct p; reflexivity. Qed.
