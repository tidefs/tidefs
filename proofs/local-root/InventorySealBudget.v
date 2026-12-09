(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* A selected exact inventory already bounds raw replay. An ordinary
   sync can repair fixed selectors but cannot stage a serial seal there.
   Serial replay keeps the existing bound on gap cost per barrier. *)
Inductive replay := Serial | Inventory.
Inductive gap (bound : nat) : replay -> nat -> Prop :=
| serial_gap n : n <= bound -> gap bound Serial n
| inventory_gap : gap bound Inventory 0.
Inductive gaps (bound : nat) (mode : replay) : nat -> nat -> Prop :=
| no_barriers : gaps bound mode 0 0
| with_barrier n spent delta :
    gaps bound mode n spent -> gap bound mode delta ->
    gaps bound mode (S n) (spent + delta).
Definition reserve mode count bound :=
  match mode with Serial => count * bound | Inventory => 0 end.
Theorem ordinary_barriers_fit_seal_budget mode count bound spent :
  gaps bound mode count spent -> spent <= reserve mode count bound.
Proof.
  intros H; induction H; [destruct mode; simpl; lia|].
  destruct H0; simpl in *; lia.
Qed.
Corollary inventory_quote_does_not_spend_record_reserve
    count bound seal records held free :
  gaps bound Inventory count seal -> records + held <= free ->
  seal + records + held <= free.
Proof.
  intros H F. apply ordinary_barriers_fit_seal_budget in H; simpl in H; lia.
Qed.
