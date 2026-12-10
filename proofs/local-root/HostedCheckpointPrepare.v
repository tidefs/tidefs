(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

Inductive result := Pending | Failed | Stable.
Inductive stage := Preparing | Selecting | Complete | Fenced.
Record witness := { incarnation : nat; frontier : nat; predecessor : nat }.
Definition exact a b := (incarnation a =? incarnation b) &&
                        (frontier a =? frontier b) &&
                        (predecessor a =? predecessor b).
Definition after_prepare completion reserved observed readback :=
  match completion with
  | Pending => Preparing
  | Failed => Fenced
  | Stable => if exact reserved observed && readback then Selecting else Fenced
  end.
Definition after_selection completion :=
  match completion with Pending => Selecting | Failed => Fenced | Stable => Complete end.

Theorem prepare_does_not_ack completion reserved observed readback :
  after_prepare completion reserved observed readback <> Complete.
Proof. destruct completion; simpl; try discriminate. destruct (_ && _); discriminate. Qed.

Theorem selection_requires_exact_stable_prepare completion reserved observed readback :
  after_prepare completion reserved observed readback = Selecting ->
  completion = Stable /\ reserved = observed /\ readback = true.
Proof.
  destruct completion; simpl; try discriminate.
  unfold exact. intros H.
  destruct (_ && _ && _ && _) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. destruct E as (((I & F) & P) & R).
  apply Nat.eqb_eq in I, F, P.
  destruct reserved, observed; simpl in *; subst; auto.
Qed.

Theorem no_reply_before_terminal_selector completion :
  after_selection completion = Complete -> completion = Stable.
Proof. destruct completion; simpl; congruence. Qed.

Print Assumptions prepare_does_not_ack.
Print Assumptions selection_requires_exact_stable_prepare.
Print Assumptions no_reply_before_terminal_selector.
