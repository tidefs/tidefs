(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive attempt := Pending | Failed | Stable.
Definition accept predecessor current state :=
  match state with
  | Stable => predecessor =? current
  | _ => false
  end.
Definition project (prior next : nat) predecessor current state :=
  if accept predecessor current state then next else prior.

Theorem unacknowledged_body_is_not_a_commit_dependency prior next predecessor current :
  project prior next predecessor current Pending = prior.
Proof. reflexivity. Qed.

Theorem acceptance_requires_exact_predecessor_and_stable_body predecessor current state :
  accept predecessor current state = true -> state = Stable /\ predecessor = current.
Proof. destruct state; cbn; try discriminate. intros H. split. reflexivity. now apply Nat.eqb_eq. Qed.
Print Assumptions acceptance_requires_exact_predecessor_and_stable_body.

Module DescriptorPressure.
(* Descriptor pressure can remove the projection handle but never
   substitute different bytes for the checked whole request. *)
Inductive backing := Loan (tag : nat) (nonzero : bool) | Mapping (tag : nat) (nonzero : bool).
Definition classify b (exact : nat) :=
  match b with
  | Loan tag has | Mapping tag has => if tag =? exact then Some has else None
  end.
Lemma close_preserves tag has exact :
  classify (Loan tag has) exact = classify (Mapping tag has) exact.
Proof. reflexivity. Qed.
Lemma no_slice tag has exact : tag <> exact -> classify (Mapping tag has) exact = None.
Proof. intro H. simpl. apply Nat.eqb_neq in H. now rewrite H. Qed.
Print Assumptions close_preserves.
Print Assumptions no_slice.
End DescriptorPressure.
