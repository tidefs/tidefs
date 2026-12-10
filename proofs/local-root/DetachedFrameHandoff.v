(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Record body := Body { key : nat; birth : nat; length : nat }.
Definition same_body a b :=
  (key a =? key b) && (birth a =? birth b) && (length a =? length b).

Inductive stage := Preparing | Computed (reported : body) | Posted | Stable.

(* The provider may finish preparation. Only the live owner continuation
   can transfer this reservation to the separate media lane. *)
Definition handoff (owner_live : bool) (wanted : body) (s : stage) :=
  match s with
  | Computed frame => if owner_live && same_body wanted frame then Posted else s
  | _ => s
  end.

Definition finish_media (exact : bool) (s : stage) :=
  match s with Posted => if exact then Stable else Posted | _ => s end.

Theorem post_from_compute_requires_exact_live_reservation live wanted reported :
  handoff live wanted (Computed reported) = Posted ->
  live = true /\ wanted = reported.
Proof.
  unfold handoff. destruct (live && same_body wanted reported) eqn:E; try discriminate.
  apply andb_true_iff in E as [L E]. split; [exact L |].
  unfold same_body in E. apply andb_true_iff in E as [E Z].
  apply andb_true_iff in E as [X Y].
  apply Nat.eqb_eq in X, Y, Z.
  destruct wanted, reported; simpl in *. subst. reflexivity.
Qed.

Theorem compute_without_live_owner_cannot_make_stable wanted reported exact :
  finish_media exact (handoff false wanted (Computed reported)) <> Stable.
Proof. discriminate. Qed.

Theorem stable_after_compute_requires_exact_media live wanted reported exact :
  finish_media exact (handoff live wanted (Computed reported)) = Stable ->
  exact = true /\ live = true /\ wanted = reported.
Proof.
  destruct (handoff live wanted (Computed reported)) eqn:E.
  - discriminate.
  - discriminate.
  - destruct exact; try discriminate.
    intros _. split; [reflexivity | now apply post_from_compute_requires_exact_live_reservation in E].
  - unfold handoff in E. destruct (live && same_body wanted reported); discriminate.
Qed.
Print Assumptions stable_after_compute_requires_exact_media.

(* A transport refusal happens before any rights were sent. Its retry carries
   bytes, but does not carry the earlier predecessor check. *)
Definition try_post (owner_live predecessor_current accepts : bool) wanted s :=
  if predecessor_current && accepts then handoff owner_live wanted s else s.

Theorem unaccepted_post_leaves_only_computed live current wanted reported :
  try_post live current false wanted (Computed reported) = Computed reported.
Proof. destruct current; reflexivity. Qed.

Theorem no_stale_retry live current wanted reported :
  try_post live false true wanted
    (try_post live current false wanted (Computed reported)) <> Posted.
Proof. rewrite unaccepted_post_leaves_only_computed. discriminate. Qed.

Theorem a_new_post_requires_fresh_predecessor live current accepts wanted reported :
  try_post live current accepts wanted (Computed reported) = Posted ->
  current = true /\ live = true /\ wanted = reported.
Proof.
  destruct current, accepts; cbn; try discriminate.
  intros H. split; [reflexivity |].
  now apply post_from_compute_requires_exact_live_reservation in H.
Qed.
Print Assumptions a_new_post_requires_fresh_predecessor.

(* Stable media verifies pieces from the same immutable input after the
   write barrier. Complete equality, not just a matching prefix, is needed. *)
From Stdlib Require Import List.
Section FixedScratchReadback.
  Context {Byte : Type}.
  Definition complete_readback (input media : list Byte)
      (expected observed : list (list Byte)) :=
    concat expected = input /\ concat observed = media /\
    Forall2 (@eq (list Byte)) expected observed.

  Lemma equal_pieces_concatenate (expected observed : list (list Byte)) :
    Forall2 (@eq (list Byte)) expected observed -> concat expected = concat observed.
  Proof. induction 1; cbn; congruence. Qed.

  Theorem complete_piecewise_readback_checks_every_byte input media expected observed :
    complete_readback input media expected observed -> input = media.
  Proof. intros [<- [<- H]]. now apply equal_pieces_concatenate. Qed.
End FixedScratchReadback.
Print Assumptions complete_piecewise_readback_checks_every_byte.
