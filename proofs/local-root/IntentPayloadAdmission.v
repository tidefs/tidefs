From Stdlib Require Import Arith Bool.

Definition admit (limit used len : nat) := used + len <=? limit.
Definition append_charge (limit used len : nat) :=
  if admit limit used len then used + len else used.

Theorem admitted_payload_stays_within_budget : forall limit used len,
  admit limit used len = true -> append_charge limit used len <= limit.
Proof. intros limit used len H. unfold append_charge. rewrite H. now apply Nat.leb_le in H. Qed.

Theorem refusal_leaves_previous_charge : forall limit used len,
  admit limit used len = false -> append_charge limit used len = used.
Proof. intros limit used len H. unfold append_charge. now rewrite H. Qed.

Print Assumptions admitted_payload_stays_within_budget.
Print Assumptions refusal_leaves_previous_charge.
