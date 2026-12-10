(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive owner := available (generation : nat) | selecting (predecessor : nat) | fenced.
Inductive reply := waiting | submitted | retired.
Definition has_credit r := match r with waiting | submitted => true | retired => false end.

Inductive step : owner * reply -> owner * reply -> Prop :=
| recheck_busy g : step (selecting g, waiting) (selecting g, waiting)
| preceding_success g : step (selecting g, waiting) (available (S g), waiting)
| preceding_failure g : step (selecting g, waiting) (fenced, waiting)
| ready g : step (available g, waiting) (selecting g, submitted)
| selected g : step (selecting g, submitted) (available (S g), retired)
| lost g : step (selecting g, submitted) (fenced, retired)
| refuse : step (fenced, waiting) (fenced, retired)
| interrupt o : step (o, waiting) (o, retired).

Theorem submitted_keeps_credit_and_uses_current_predecessor o r n :
  step (o, r) (selecting n, submitted) ->
  o = available n /\ r = waiting /\ has_credit r = true /\ has_credit submitted = true.
Proof. inversion 1; subst; auto. Qed.

Theorem selecting_does_not_dispatch_waiter g o r :
  step (selecting g, waiting) (o, r) -> r <> submitted.
Proof. inversion 1; discriminate. Qed.

Theorem interrupt_cannot_retire_a_submitted_reply g o :
  step (selecting g, submitted) (o, retired) -> o = available (S g) \/ o = fenced.
Proof. inversion 1; auto. Qed.

Print Assumptions submitted_keeps_credit_and_uses_current_predecessor.
Print Assumptions selecting_does_not_dispatch_waiter.
Print Assumptions interrupt_cannot_retire_a_submitted_reply.
