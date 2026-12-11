(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool NArith.NArith Lists.List Lia.
Import ListNotations.
Open Scope N_scope.

(* Projection of the synchronous Join wrapper onto its retained session ID.
   [eligible] is the other arm guards (healthy, requested, disarmed, idle,
   no conflicting close, release or command). Close and release do not write
   this ID. Words at the RTL comparator are unsigned, exactly 64 bits. *)
Definition armed (eligible : bool) (retained presented : N) : bool :=
  eligible && (retained <? presented).

Inductive control := Arm (eligible : bool) (presented : N) | Hold | Reset.
Definition step (retained : N) (edge : control) : N :=
  match edge with
  | Arm eligible presented => if armed eligible retained presented then presented else retained
  | Hold => retained
  | Reset => 0
  end.

Definition uninterrupted (edge : control) : Prop := edge <> Reset.

Lemma nonreset_step_never_rewinds retained edge :
  uninterrupted edge -> retained <= step retained edge.
Proof.
  destruct edge as [eligible presented | |]; cbn.
  - intros _. destruct (armed eligible retained presented) eqn:A; [|apply N.le_refl].
    unfold armed in A. apply andb_true_iff in A as [_ A].
    apply N.ltb_lt in A. now apply N.lt_le_incl.
  - intros _. apply N.le_refl.
  - intros H. exact (False_rect _ (H eq_refl)).
Qed.

Lemma nonreset_history_never_rewinds edges retained :
  Forall uninterrupted edges -> retained <= fold_left step edges retained.
Proof.
  intros H. revert retained. induction H; cbn; intros retained; [apply N.le_refl|].
  exact (N.le_trans _ _ _ (nonreset_step_never_rewinds retained x H) (IHForall (step retained x))).
Qed.

Theorem arm_refusal_preserves_epoch eligible retained presented :
  presented <= retained ->
  armed eligible retained presented = false /\ step retained (Arm eligible presented) = retained.
Proof.
  intros H. unfold armed. apply N.ltb_ge in H. cbn. unfold armed.
  now rewrite H, andb_false_r.
Qed.

(* All intervening legal arms, closes and releases preserve this lower bound,
   not just the comparison with the immediately preceding incarnation. *)
Theorem old_epoch_cannot_rearm retained edges eligible presented :
  Forall uninterrupted edges -> presented <= retained ->
  let current := fold_left step edges retained in
  armed eligible current presented = false /\ step current (Arm eligible presented) = current.
Proof.
  intros Trace Old. cbv zeta. apply arm_refusal_preserves_epoch.
  exact (N.le_trans _ _ _ Old (nonreset_history_never_rewinds edges retained Trace)).
Qed.

Theorem exhausted_epoch_refuses eligible presented :
  presented < 2 ^ 64 -> armed eligible (2 ^ 64 - 1) presented = false.
Proof.
  intros Bound. assert (Fits : presented <= 2 ^ 64 - 1).
  { change (presented <= 18446744073709551615).
    change (presented < 18446744073709551616) in Bound. lia. }
  exact (proj1 (arm_refusal_preserves_epoch eligible _ _ Fits)).
Qed.
