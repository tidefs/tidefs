(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.

(* Buffered edits have not paid a materialization tick. Every actual
   closer must be in the materialized prefix; range waiters must move
   with the excluded suffix. The original force lasts until selection. *)
Definition separated epoch forced front oldest deferred witness :=
  (epoch =? forced) && (front <? oldest) && deferred && witness.
Definition covers epoch selected through version :=
  (epoch =? selected) && (version <=? through).
Theorem all_forced_closers e f c s d w v : separated e f c s d w = true ->
  v <= c -> covers f e c v = true.
Proof. unfold separated, covers. rewrite !andb_true_iff, !Nat.eqb_eq, Nat.leb_le. intuition lia. Qed.
Theorem no_deferred_success e f c s d w v : separated e f c s d w = true ->
  s <= v -> covers f e c v = false.
Proof. unfold separated, covers. rewrite !andb_true_iff, Nat.ltb_lt. intros.
  rewrite andb_false_iff, Nat.leb_gt. right. lia. Qed.
Theorem overlapping_stays_joined e f c s d w : s <= c -> separated e f c s d w = false.
Proof. unfold separated. rewrite !andb_false_iff, Nat.ltb_ge. tauto. Qed.
Theorem charge_conserved paid younger : (paid + younger) - paid = younger.
Proof. lia. Qed.
Print Assumptions all_forced_closers.
Print Assumptions no_deferred_success.
Print Assumptions overlapping_stays_joined.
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
