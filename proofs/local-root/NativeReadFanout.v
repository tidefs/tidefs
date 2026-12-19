(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One already-posted immutable READ. The packed prefix is allocated once
   per unique; withdrawal leaves a dead entry until the loan retires. *)
Definition Reply := (nat * bool)%type.
Definition live (replies : list Reply) := existsb snd replies.
Definition cap := 5.

Fixpoint withdraw (target : nat) (replies : list Reply) : list Reply * bool :=
  match replies with
  | [] => ([], false)
  | (u, active) :: rest =>
      if target =? u then ((u, false) :: rest, active)
      else let '(remaining, replied) := withdraw target rest in
           ((u, active) :: remaining, replied)
  end.

Definition join (exact no_older within_deadline : bool) (u : nat) (replies : list Reply) :=
  if exact && no_older && within_deadline && live replies && (length replies <? cap)
  then replies ++ [(u, true)] else replies.

Inductive Outcome := Pending | CheckStage | Retire | Fence.
Definition provider (terminal known : bool) (replies : list Reply) : Outcome :=
  if known then
    if terminal then if live replies then CheckStage else Retire else Pending
  else Fence.

Theorem withdraw_keeps_all_names target replies :
  map fst (fst (withdraw target replies)) = map fst replies.
Proof.
  induction replies as [|[u b] rest IH]; simpl; [reflexivity|].
  destruct (target =? u); [reflexivity|].
  destruct (withdraw target rest); simpl in *; now rewrite IH.
Qed.

Theorem withdraw_preserves_other_name target other replies :
  target <> other ->
  find (fun entry => fst entry =? other) (fst (withdraw target replies)) =
  find (fun entry => fst entry =? other) replies.
Proof.
  intros H. induction replies as [|[u b] rest IH]; simpl; [reflexivity|].
  destruct (target =? u) eqn:E.
  - apply Nat.eqb_eq in E; subst u. apply Nat.eqb_neq in H. simpl; now rewrite H.
  - destruct (withdraw target rest); simpl in *. destruct (u =? other); auto.
Qed.

Theorem withdrawal_cannot_reply_again target replies :
  snd (withdraw target (fst (withdraw target replies))) = false.
Proof.
  induction replies as [|[u b] rest IH]; simpl; [reflexivity|].
  destruct (target =? u) eqn:E.
  - simpl; now rewrite E.
  - destruct (withdraw target rest) as [remaining replied]. simpl in *. rewrite E.
    destruct (withdraw target remaining); exact IH.
Qed.

Theorem withdraw_cannot_open_an_admission_slot target replies :
  length (fst (withdraw target replies)) = length replies.
Proof.
  pose proof (f_equal (@length nat) (withdraw_keeps_all_names target replies)) as H.
  now repeat rewrite length_map in H.
Qed.

Theorem join_respects_cap exact no_older within_deadline u replies :
  length replies <= cap -> length (join exact no_older within_deadline u replies) <= cap.
Proof.
  intros H. unfold join. destruct (_ && (length replies <? cap)) eqn:E; [|exact H].
  apply andb_true_iff in E as [_ E]. apply Nat.ltb_lt in E.
  rewrite length_app; simpl; lia.
Qed.

Theorem older_work_is_not_bypassed exact within_deadline u replies :
  join exact false within_deadline u replies = replies.
Proof. now destruct exact. Qed.

Theorem vacant_reply_does_not_revive_loan exact no_older within_deadline u replies :
  live replies = false -> join exact no_older within_deadline u replies = replies.
Proof. unfold join; intros H; rewrite H; now rewrite andb_false_r. Qed.

Theorem dead_replies_do_not_advance terminal known replies :
  live replies = false -> provider terminal known replies <> CheckStage.
Proof. intros H. unfold provider. rewrite H. now destruct known, terminal. Qed.

Theorem unknown_outcome_fences terminal replies :
  provider terminal false replies = Fence.
Proof. reflexivity. Qed.

Print Assumptions withdraw_preserves_other_name.
Print Assumptions withdrawal_cannot_reply_again.
Print Assumptions withdraw_cannot_open_an_admission_slot.
Print Assumptions join_respects_cap.
Print Assumptions older_work_is_not_bypassed.
Print Assumptions vacant_reply_does_not_revive_loan.
Print Assumptions dead_replies_do_not_advance.
Print Assumptions unknown_outcome_fences.
