(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

Definition write_pages := 5 * 9 + 1 + 2 * 9.
Definition mkdir_pages := 2 * 9 + 4.
Definition control_pages := 20.
Definition held writes := writes * write_pages + control_pages.

(* Pages count the union of live and retained reachability. A collecting
   transition can protect at most [used] new pages; it need not free any
   predecessor page. Pending data charges survive the namespace edit. *)
Definition funded free writes := held writes <= free.
Definition admits free writes := Nat.leb (held writes + mkdir_pages) free.

Theorem one_short_leaves_a_funded_predecessor :
  funded 169 2 /\ admits 169 2 = false /\ admits 170 2 = true.
Proof. repeat split; cbv; lia. Qed.

Theorem collection_cannot_spend_either_grant free writes used freed :
  admits free writes = true -> used <= mkdir_pages ->
  funded (free - used + freed) writes.
Proof. unfold admits, funded; intro H; apply Nat.leb_le in H; lia. Qed.

Theorem collection_after_cancellation free issued still_pending used freed :
  admits free issued = true -> still_pending <= issued -> used <= mkdir_pages ->
  funded (free - used + freed) still_pending.
Proof.
  unfold admits, funded, held, mkdir_pages, write_pages in *.
  intro H; apply Nat.leb_le in H; cbn in *; lia.
Qed.

Theorem selecting_one_write_preserves_the_other free remaining used freed :
  funded free (S remaining) -> used <= write_pages -> funded (free - used + freed) remaining.
Proof. unfold funded, held, write_pages in *; cbn in *; lia. Qed.

Theorem interval_is_disjoint pending first consumed candidate :
  pending < first -> first <= candidate < first + consumed -> pending <> candidate.
Proof. lia. Qed.

Print Assumptions one_short_leaves_a_funded_predecessor.
Print Assumptions collection_cannot_spend_either_grant.
Print Assumptions collection_after_cancellation.
Print Assumptions selecting_one_write_preserves_the_other.
Print Assumptions interval_is_disjoint.
