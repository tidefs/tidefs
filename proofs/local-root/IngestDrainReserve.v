(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Per member, after excluding allocator recovery space. [other] includes
   the other writers and durable promises; [owed] is already admitted work
   still needed to drain. Neither includes bytes already on the member. *)
Definition admits_drain free other owed stage finish :=
  (other + owed + stage + finish <=? free).

Theorem stage_keeps_both_drain_claims free other owed stage finish actual :
  admits_drain free other owed stage finish = true -> actual <= stage ->
  other + owed + finish <= free - actual.
Proof. unfold admits_drain. rewrite Nat.leb_le. lia. Qed.

Theorem a_stage_that_fits_can_still_block_a_drain free other owed stage finish :
  free < other + owed + stage + finish ->
  admits_drain free other owed stage finish = false.
Proof. unfold admits_drain. apply Nat.leb_gt. Qed.

(* Consume a drain grant only alongside the matching allocation. Other
   pending grants and reserve need not be temporarily released. *)
Theorem charging_a_drain_preserves_remaining_space free other owed spent :
  other + owed <= free -> spent <= owed ->
  free - spent - (other + (owed - spent)) = free - (other + owed).
Proof. lia. Qed.

(* Completion capacity is not interchangeable with append credit. A single
   use retains its slot until the provider is terminal and collected. *)
Definition release_slot terminal collected := terminal && collected.

Theorem submission_cannot_release_completion collected :
  release_slot false collected = false.
Proof. reflexivity. Qed.

Theorem terminal_alone_does_not_release_completion terminal :
  release_slot terminal false = false.
Proof. apply andb_false_r. Qed.

Print Assumptions stage_keeps_both_drain_claims.
Print Assumptions a_stage_that_fits_can_still_block_a_drain.
Print Assumptions charging_a_drain_preserves_remaining_space.
Print Assumptions submission_cannot_release_completion.
Print Assumptions terminal_alone_does_not_release_completion.
