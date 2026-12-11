(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.

(* The inventory must fit in a staging run before selection. Disjoint future
   publications cannot count that occupied suffix again, even if an earlier
   frontier or another lifetime would make the bytes look available. *)
Theorem staging_is_not_future_credit large small inventory control reserve :
  small < inventory -> large - inventory < control + reserve ->
  ~(inventory <= small \/ inventory + control + reserve <= large).
Proof. lia. Qed.

Theorem one_range_debit_is_not_a_complete_quote large small inventory control reserve body :
  0 <= body -> small < inventory -> large < inventory + control + reserve ->
  ~(inventory <= small \/ inventory + control + reserve + body <= large).
Proof. lia. Qed.

Theorem captured_inventory_precludes_a_contiguous_reserve
    staging_capacity primary_capacity inventory reserve :
  staging_capacity = 69632 -> primary_capacity = 8425472 ->
  inventory = 253952 -> reserve = 8371200 ->
  ~(inventory <= staging_capacity \/ inventory + reserve <= primary_capacity).
Proof. intros. subst. lia. Qed.

Print Assumptions staging_is_not_future_credit.
Print Assumptions one_range_debit_is_not_a_complete_quote.
Print Assumptions captured_inventory_precludes_a_contiguous_reserve.
