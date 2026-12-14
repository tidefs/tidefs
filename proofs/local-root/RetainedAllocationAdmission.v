(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool Lia.

(* The provider already authenticated the retained root set and computed
   its allocation. The cache keeps a copy only when the ledger funds it. *)
Definition capture (answer bytes free : nat) : option nat :=
  if bytes <=? free then Some answer else None.
Definition use_or_verify (cached : option nat) (verified : nat) :=
  match cached with Some answer => answer | None => verified end.

Theorem retention_does_not_change_the_capacity_input answer bytes free :
  use_or_verify (capture answer bytes free) answer = answer.
Proof. unfold use_or_verify, capture. now destruct (bytes <=? free). Qed.

Theorem no_room_does_not_publish_a_copy answer bytes free :
  free < bytes -> capture answer bytes free = None.
Proof. intro H. unfold capture. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

Print Assumptions retention_does_not_change_the_capacity_input.
Print Assumptions no_room_does_not_publish_a_copy.
