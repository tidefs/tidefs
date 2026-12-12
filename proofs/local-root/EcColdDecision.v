(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Require Import ReceiptedCheckpoint.
Import ListNotations.

(* Every member has the exact durable prepare and predecessor. The first
   durable choice can live on an omitted member. Compare the same four
   surviving observations against complete-roster recovery, not an ack. *)
Definition all_prepared := repeat (Predecessor true) 6.
Definition hidden_first := Successor true :: repeat (Predecessor true) 5.
Definition observed_four (members : list roster_member) := skipn 2 members.

Theorem same_survivors_different_complete_roster_decisions :
  observed_four all_prepared = observed_four hidden_first /\
  decide_roster true all_prepared = KeepPredecessor /\
  decide_roster true hidden_first = CompleteSuccessor.
Proof. repeat split; reflexivity. Qed.

Theorem survival_only_cannot_agree_with_both (pick : list roster_member -> roster_decision) :
  ~ (pick (observed_four all_prepared) = KeepPredecessor /\
     pick (observed_four hidden_first) = CompleteSuccessor).
Proof. cbv [observed_four all_prepared hidden_first skipn repeat]. intros [A B]. congruence. Qed.

(* Cardinality for a portable completed-decision witness: healthy present
   copies occupy distinct members, and at most two of them can be lost.
   This says nothing about a partial witness write, stale proof, conflicting
   decisions, or location on actual independent failure domains. *)
Definition guaranteed_copy copies max_lost := max_lost <? copies.
Theorem three_exact_copies_are_minimal_for_any_two_omissions copies :
  guaranteed_copy copies 2 = true <-> 3 <= copies.
Proof. unfold guaranteed_copy. rewrite Nat.ltb_lt. lia. Qed.

Print Assumptions same_survivors_different_complete_roster_decisions.
Print Assumptions survival_only_cannot_agree_with_both.
Print Assumptions three_exact_copies_are_minimal_for_any_two_omissions.
