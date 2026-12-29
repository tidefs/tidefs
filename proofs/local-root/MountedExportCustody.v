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

(* Matches the in-memory raw gate. A step represents a completed write,
   sync and readback on the next retained member of the verified roster.
   Label transfer also requires the actual import lock, not just drain. *)
Module TerminalHandoff.
Inductive gate := Idle | Busy | Sealing (left : nat) | Ready | Failed | Spent.
Definition ordinary g := match g with Idle => true | _ => false end.
Definition start g := match g with Idle => Sealing 3 | _ => g end.
Definition complete g (ok : bool) :=
  match g with
  | Sealing (S n) => if ok then match n with 0 => Ready | _ => Sealing n end else Failed
  | _ => g
  end.
Definition issue a b c := complete (complete (complete (start Idle) a) b) c.
Definition labels g (exclusive : bool) :=
  match g with Ready | Idle => if exclusive then Some Spent else None | _ => None end.
Theorem ec_labels_require_all a b c e : labels (issue a b c) e = Some Spent <->
  a = true /\ b = true /\ c = true /\ e = true.
Proof. destruct a,b,c,e; cbn; intuition discriminate. Qed.
Theorem no_early_transfer n e : labels (Sealing n) e = None.
Proof. reflexivity. Qed.
Theorem no_recovery_by_retry b e :
  complete (start Failed) b = Failed /\ labels Failed e = None.
Proof. split; reflexivity. Qed.
Theorem no_ordinary_after_cut g b : ordinary g = false -> ordinary (complete g b) = false.
Proof. destruct g as [| |[|[|n]]| | |], b; cbn; intuition discriminate. Qed.
Theorem no_double_grant g e next e' : labels g e = Some next -> labels next e' = None.
Proof. destruct g,e; cbn; intros H; inversion H; reflexivity. Qed.
Theorem no_seal_while_busy : start Busy = Busy /\ ordinary (start Idle) = false.
Proof. split; reflexivity. Qed.
Print Assumptions ec_labels_require_all.
Print Assumptions no_early_transfer.
Print Assumptions no_recovery_by_retry.
Print Assumptions no_ordinary_after_cut.
Print Assumptions no_double_grant.
Print Assumptions no_seal_while_busy.
End TerminalHandoff.
