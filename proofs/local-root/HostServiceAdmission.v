(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* One lane of an all-lane reservation. Every lane must satisfy the
   predicate before any descriptor response is sent. *)
Record slots := Slots { active : nat; reserved : nat }.
Definition fits limit used extra := active used + reserved used + extra <= limit.
Definition reserve used width := Slots (active used) (reserved used + width).
Definition rollback used width := Slots (active used) (reserved used - width).
Definition publish used width := Slots (active used + width) (reserved used - width).

Theorem no_lane_lent_before_full_response used width :
  active (reserve used width) = active used.
Proof. reflexivity. Qed.

Theorem partial_response_returns_exact_capacity used width :
  rollback (reserve used width) width = used.
Proof. destruct used as [a r]. unfold rollback, reserve. simpl. f_equal. lia. Qed.

Theorem full_response_keeps_total_capacity limit used width :
  fits limit used width -> fits limit (publish (reserve used width) width) 0.
Proof. destruct used as [a r]. unfold fits, publish, reserve. simpl. lia. Qed.

(* A half-read contract has not reserved a lane. Another compatible
   import still faces the original physical capacity test. *)
Theorem incomplete_contract_does_not_change_peer_admission limit used width :
  fits limit (reserve used 0) width <-> fits limit used width.
Proof. unfold fits, reserve. simpl. lia. Qed.

Print Assumptions no_lane_lent_before_full_response.
Print Assumptions partial_response_returns_exact_capacity.
Print Assumptions full_response_keeps_total_capacity.
Print Assumptions incomplete_contract_does_not_change_peer_admission.
