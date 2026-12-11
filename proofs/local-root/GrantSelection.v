(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Lia.

(* On one required member, free already excludes the recovery reserve.
   Dependencies and the selector cost [append] before the grant is durable. *)
Definition can_select (free append pending next_floor : nat) :=
  append + pending + next_floor <= free.

Theorem selection_leaves_grant free append pending next_floor :
  can_select free append pending next_floor ->
  append <= free /\ next_floor + pending <= free - append.
Proof. unfold can_select; lia. Qed.

Theorem separate_checks_can_overpromise free append pending next_floor :
  free = pending + next_floor -> 0 < append <= free ->
  ~ can_select free append pending next_floor.
Proof. unfold can_select; lia. Qed.
