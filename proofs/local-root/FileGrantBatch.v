(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Lia.

(* One settled append window. [floor] prices the predecessor and the
   independent promises. [work] prices the entire earlier accepted batch and
   its checkpoint. [retry] is a budget still available after any prefix. *)
Definition funded (credit floor work retry : nat) :=
  floor + work + retry <= credit.

Theorem grant_survives_staging credit floor work retry prefix :
  funded credit floor work retry -> prefix <= work ->
  floor + retry + (work - prefix) <= credit - prefix.
Proof. unfold funded; lia. Qed.

Theorem close_before_admission credit floor work retry incoming next_floor :
  funded credit floor work retry -> next_floor <= floor ->
  ~ funded credit floor (work + incoming) retry ->
  floor + retry <= credit - work /\ next_floor + retry <= credit - work.
Proof. unfold funded; lia. Qed.

(* Waiting for an unacknowledged extension is not safe once its staging
   crosses the predecessor floor, even when the new root would fit. *)
Theorem final_root_alone_is_insufficient credit floor staged next_floor :
  staged + next_floor <= credit -> credit < staged + floor ->
  next_floor <= credit - staged /\ credit - staged < floor.
Proof. lia. Qed.
