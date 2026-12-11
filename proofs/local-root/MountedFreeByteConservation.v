(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.

(* Byte conservation only: relocation keeps the same retained bytes.
   Assume no alternate encoding or sharing of the 32 surviving frames;
   charge one disjoint reserve and stop but no staging or temporary copies. *)
Definition gross_free : Z := 12341388.
Definition file_and_reserve : Z := 32 * 131340 + 8371200 + 96.

Theorem relocation_cannot_fund_full_file capacity retained moved inventory :
  capacity - retained = gross_free -> 0 <= moved -> 0 <= inventory ->
  capacity - (retained - moved + moved) < file_and_reserve + inventory.
Proof. unfold gross_free, file_and_reserve; lia. Qed.

Theorem additional_retirements_need_at_least released inventory :
  gross_free + released >= file_and_reserve + inventory ->
  released >= 232788 + inventory.
Proof. unfold gross_free, file_and_reserve; lia. Qed.

Print Assumptions relocation_cannot_fund_full_file.
Print Assumptions additional_retirements_need_at_least.
