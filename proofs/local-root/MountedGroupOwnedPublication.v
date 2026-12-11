From Stdlib Require Import Arith Lia List.
Import ListNotations.

(* The owner retains the old buffer and its exact claim until the selected
   root names the candidate. A clean refusal keeps the same owner state. *)
Inductive attempt := Refused | Uncertain | Selected.
Definition visible {A} (outcome : attempt) (old incoming : list A) :=
  match outcome with Selected => old ++ incoming | _ => old end.
Definition admitted (outcome : attempt) :=
  match outcome with Selected => true | _ => false end.
Definition retryable (outcome : attempt) :=
  match outcome with Refused => true | _ => false end.

Theorem no_appended_bytes_or_lost_prefix_on_refusal A (old incoming : list A) :
  visible Refused old incoming = old /\ admitted Refused = false.
Proof. split; reflexivity. Qed.

Theorem acknowledged_group_selects_the_whole_prefix A outcome (old new : list A) :
  admitted outcome = true -> visible outcome old new = old ++ new.
Proof. destruct outcome; cbn; congruence. Qed.

Theorem uncertain_group_does_not_retry : retryable Uncertain = false.
Proof. reflexivity. Qed.

(* Physical credit is partitioned before starting. The participating claim
   can pay its own spend but cannot subtract any sibling's debit. *)
Theorem spend_own_claim_preserves_siblings own siblings stage closure following serial :
  own + siblings <= serial -> stage + closure + following + siblings <= serial ->
  siblings <= serial - (stage + closure + following).
Proof. lia. Qed.

Print Assumptions no_appended_bytes_or_lost_prefix_on_refusal.
Print Assumptions acknowledged_group_selects_the_whole_prefix.
Print Assumptions uncertain_group_does_not_retry.
Print Assumptions spend_own_claim_preserves_siblings.

(* Turnover may change the raw frontier, but does not publish an EOF. *)
Definition at_fresh_frontier quoted live := Nat.eqb quoted live.

Theorem moved_frontier_requires_fresh_group_quote before after :
  before <> after -> at_fresh_frontier before after = false.
Proof. apply Nat.eqb_neq. Qed.
Print Assumptions moved_frontier_requires_fresh_group_quote.
