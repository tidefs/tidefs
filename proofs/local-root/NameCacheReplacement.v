(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* One cache holds a live victim charge in a shared budget. Insertion
   reserves positive growth before eviction and releases any shrink only
   after eviction. Model one budget scope; the governor checks all scopes. *)
Definition replace (resident victim incoming free : nat) : nat * nat :=
  if incoming - victim <=? free then
    (resident - victim + incoming, free - (incoming - victim) + (victim - incoming))
  else (resident, free).

Theorem refused_growth_keeps_residency resident victim incoming free :
  free < incoming - victim -> replace resident victim incoming free = (resident, free).
Proof. intro H. unfold replace. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

Theorem replacement_conserves_budget resident victim incoming free :
  victim <= resident ->
  fst (replace resident victim incoming free) + snd (replace resident victim incoming free)
  = resident + free.
Proof.
  intro H. unfold replace. destruct (incoming - victim <=? free) eqn:E; simpl; auto.
  apply Nat.leb_le in E. lia.
Qed.

Print Assumptions refused_growth_keeps_residency.
Print Assumptions replacement_conserves_budget.
