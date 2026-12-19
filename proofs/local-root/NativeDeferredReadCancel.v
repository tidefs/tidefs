(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Inductive Kind := Read | Other.
Record Frame := frame { unique : nat; kind : Kind; body : list nat }.

Definition matches target f :=
  match kind f with Read => Nat.eqb target (unique f) | Other => false end.

(* The caller has already checked the native session and its ACL. A
   frame in this FIFO has not been dispatched and has no provider loan. *)
Fixpoint cancel target queue : list Frame * bool :=
  match queue with
  | [] => ([], false)
  | f :: rest =>
      if matches target f then (rest, true)
      else let '(surviving, replied) := cancel target rest in (f :: surviving, replied)
  end.

Theorem named_read_is_the_only_removed_frame target queue surviving :
  cancel target queue = (surviving, true) ->
  exists before f tail, queue = before ++ f :: tail /\
    surviving = before ++ tail /\ kind f = Read /\ unique f = target.
Proof.
  revert surviving. induction queue as [|f rest IH]; simpl; intros surviving H.
  - discriminate.
  - destruct (matches target f) eqn:E.
    + injection H as <-. unfold matches in E. destruct (kind f) eqn:K; [|discriminate].
      apply Nat.eqb_eq in E. exists [], f, rest. auto.
    + destruct (cancel target rest) as [tail yes] eqn:C. destruct yes; [|discriminate].
      injection H as <-. destruct (IH tail eq_refl) as [before [hit [after [A [B [D U]]]]]].
      exists (f :: before), hit, after. simpl. now subst rest tail.
Qed.

Theorem no_reply_keeps_exact_queue target queue surviving :
  cancel target queue = (surviving, false) -> surviving = queue.
Proof.
  revert surviving. induction queue as [|f rest IH]; simpl; intros surviving H.
  - now injection H as <-.
  - destruct (matches target f); [discriminate|].
    destruct (cancel target rest) as [tail yes] eqn:C. destruct yes; [discriminate|].
    injection H as <-. now rewrite (IH tail eq_refl).
Qed.

Theorem a_missing_unique_cannot_be_cancelled target queue :
  ~ In target (map unique queue) -> cancel target queue = (queue, false).
Proof.
  intros Absent. destruct (cancel target queue) as [surviving replied] eqn:C.
  destruct replied.
  - apply named_read_is_the_only_removed_frame in C as [before [f [tail [Q [_ [_ U]]]]]].
    exfalso. apply Absent. subst target queue. apply in_map. apply in_or_app. right. now left.
  - apply no_reply_keeps_exact_queue in C. now subst surviving.
Qed.

Theorem cancel_preserves_four_frame_bound target queue :
  length queue <= 4 -> length (fst (cancel target queue)) <= 4.
Proof.
  destruct (cancel target queue) as [surviving replied] eqn:C; simpl; intros Bound.
  destruct replied.
  - apply named_read_is_the_only_removed_frame in C as [before [f [tail [Q [S _]]]]].
    subst queue surviving. repeat rewrite length_app in *. simpl in *. lia.
  - apply no_reply_keeps_exact_queue in C. now subst surviving.
Qed.

(* A live provider credit is stored outside the unstarted queue. A reply
   from this action never changes the independently maintained loans. *)
Definition interrupt target (custody : list nat) queue := (custody, cancel target queue).

Theorem interrupt_preserves_provider_custody target custody queue :
  fst (interrupt target custody queue) = custody.
Proof. reflexivity. Qed.

Print Assumptions named_read_is_the_only_removed_frame.
Print Assumptions no_reply_keeps_exact_queue.
Print Assumptions a_missing_unique_cannot_be_cancelled.
Print Assumptions cancel_preserves_four_frame_bound.
Print Assumptions interrupt_preserves_provider_custody.
