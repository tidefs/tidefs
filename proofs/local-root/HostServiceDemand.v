(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* Abstract operation units. The packet length is not part of this
   definition; every attempted pass and barrier contributes demand. *)
Definition barrier_cost reads writes durability := 1 + reads + writes + durability.
Definition lag floor settled running := settled - floor + running.
Definition rank lane_base clock_floor settled running :=
  lane_base + lag clock_floor settled running.

Theorem equivalent_body_two_passes_cost_more body durability :
  0 < body -> barrier_cost body body durability > barrier_cost 0 body durability.
Proof. unfold barrier_cost. lia. Qed.

Theorem unsettled_work_is_visible_to_a_sibling_lane base floor spent held :
  0 < held -> rank base floor spent held > rank base floor spent 0.
Proof. unfold rank, lag. lia. Qed.

Theorem aged_idle_service_does_not_enter_the_lane_floor base floor settled :
  settled <= floor -> rank base floor settled 0 = base.
Proof. unfold rank, lag. lia. Qed.

Print Assumptions equivalent_body_two_passes_cost_more.
Print Assumptions unsettled_work_is_visible_to_a_sibling_lane.
Print Assumptions aged_idle_service_does_not_enter_the_lane_floor.
