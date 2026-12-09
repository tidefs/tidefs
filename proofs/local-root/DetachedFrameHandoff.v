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
