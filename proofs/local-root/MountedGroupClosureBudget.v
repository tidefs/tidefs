(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.

(* Same-cut serial bytes only. Held data and publication bytes are disjoint;
   costs assume a measured/verified bound at the caller's authority. *)
Theorem closing_preserves_reserve free reserve held incoming close close_bound :
  close <= close_bound -> reserve + held + incoming + close_bound <= free ->
  reserve <= free - held - incoming - close.
Proof. lia. Qed.

Theorem other_claims_are_not_the_closure_budget free reserve held incoming close :
  0 <= close -> free = reserve + held + incoming ->
  reserve <= free - held - incoming - close -> close = 0.
Proof. lia. Qed.

Theorem observed_first_fill_crosses_reserve : 8406281 - 535321 < 8371200.
Proof. lia. Qed.

Print Assumptions closing_preserves_reserve.
Print Assumptions other_claims_are_not_the_closure_budget.
Print Assumptions observed_first_fill_crosses_reserve.
