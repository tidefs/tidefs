(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive Phase := BeforePool | Serving | Drained | Uncertain.
Inductive Source := ActivationRoster | CurrentRoster | ResolvedPaths.
Definition select (phase : Phase) (source : Source) (same_import exclusive exact : bool) :=
  same_import && exclusive && exact &&
  match phase, source with
  | BeforePool, ActivationRoster | Drained, CurrentRoster => true
  | _, _ => false
  end.
Theorem no_path_reopen phase i l e : select phase ResolvedPaths i l e = false.
Proof. unfold select. destruct phase; now rewrite andb_false_r. Qed.
Theorem drained_uses_current i l e : select Drained ActivationRoster i l e = false.
Proof. unfold select. now rewrite andb_false_r. Qed.
Theorem no_uncertain_export source i l e : select Uncertain source i l e = false.
Proof. unfold select. destruct source; now rewrite andb_false_r. Qed.
Print Assumptions no_path_reopen.
Print Assumptions drained_uses_current.
Print Assumptions no_uncertain_export.

(* The admission snapshot is not the serving label. The sole transition
   allowed for a fixed roster is the verified bootstrap from zero to one. *)
From Stdlib Require Import Arith.
Definition fixed_writer_generation admitted recovered selected same_roster :=
  same_roster && (selected =? recovered) &&
  ((selected =? admitted) || ((admitted =? 0) && (selected =? 1))).
Theorem runtime_epoch_is_not_a_label admitted recovered selected roster :
  selected <> recovered -> fixed_writer_generation admitted recovered selected roster = false.
Proof. intros H. apply Nat.eqb_neq in H. unfold fixed_writer_generation.
  destruct roster; simpl; [now rewrite H | reflexivity]. Qed.
Theorem bootstrap_is_verified : fixed_writer_generation 0 1 1 true = true.
Proof. reflexivity. Qed.
Theorem fixed_writer_does_not_replace_roster admitted recovered selected :
  fixed_writer_generation admitted recovered selected false = false.
Proof. reflexivity. Qed.
Print Assumptions runtime_epoch_is_not_a_label.
Print Assumptions bootstrap_is_verified.
Print Assumptions fixed_writer_does_not_replace_roster.
