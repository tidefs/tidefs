(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One cache holds a live victim charge in a shared budget. Insertion
   reserves positive growth before eviction and releases any shrink only
   after eviction. Model one budget scope; the governor checks all scopes. *)
Definition replace (resident victim incoming free : nat) : nat * nat :=
  if incoming - victim <=? free then
    (resident - victim + incoming, free - (incoming - victim) + (victim - incoming))
  else (resident, free).

Theorem refused_growth_keeps_residency resident victim incoming free :
  free < incoming - victim -> replace resident victim incoming free = (resident, free).
Proof. intro H. unfold replace. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.

Theorem replacement_conserves_budget resident victim incoming free :
  victim <= resident ->
  fst (replace resident victim incoming free) + snd (replace resident victim incoming free)
  = resident + free.
Proof.
  intro H. unfold replace. destruct (incoming - victim <=? free) eqn:E; simpl; auto.
  apply Nat.leb_le in E. lia.
Qed.

Print Assumptions refused_growth_keeps_residency.
Print Assumptions replacement_conserves_budget.

(* An observation is recorded once. If a distinct identity cannot fit,
   live rollback loses its ability to notify every observed kernel entry. *)
Definition observe (limit count : nat) (incomplete known fits : bool) :=
  if incomplete then (count, true)
  else if known then (count, false)
  else if fits && (count <? limit) then (S count, false)
  else (count, true).

Definition may_replace (captured observed : nat) (incomplete notified : bool) :=
  negb incomplete && (captured =? observed) && notified.

Theorem rollback_observations_stay_bounded limit count incomplete known fits :
  count <= limit -> fst (observe limit count incomplete known fits) <= limit.
Proof.
  intros H. unfold observe.
  destruct incomplete, known, (fits && (count <? limit)) eqn:E; cbn; try lia.
  apply andb_true_iff in E as [_ E]. apply Nat.ltb_lt in E. lia.
Qed.

Theorem rollback_observation_loss_is_sticky limit count known fits :
  observe limit count true known fits = (count, true).
Proof. reflexivity. Qed.

Theorem rollback_publication_requires_unchanged_complete_history captured observed incomplete notified :
  may_replace captured observed incomplete notified = true <->
  incomplete = false /\ captured = observed /\ notified = true.
Proof. unfold may_replace; rewrite !andb_true_iff, negb_true_iff, Nat.eqb_eq; tauto. Qed.

Print Assumptions rollback_observations_stay_bounded.
Print Assumptions rollback_observation_loss_is_sticky.
Print Assumptions rollback_publication_requires_unchanged_complete_history.

(* Removing name bytes does not relinquish retained vector storage. The
   last removal frees the vector; sibling credits are not part of this step. *)
Definition negative_release (remaining backing removed : nat) :=
  removed + if remaining =? 0 then backing else 0.

Theorem sparse_negative_release_keeps_backing remaining backing removed :
  remaining <> 0 -> negative_release remaining backing removed = removed.
Proof. intro H. unfold negative_release. apply Nat.eqb_neq in H. rewrite H. lia. Qed.

Theorem empty_negative_release_frees_backing backing removed :
  negative_release 0 backing removed = removed + backing.
Proof. reflexivity. Qed.

Print Assumptions sparse_negative_release_keeps_backing.
Print Assumptions empty_negative_release_frees_backing.

(* Names are owned twice, by the hash table and the LRU queue. Invalidation
   discards these copies, but releases backing only when it is destroyed. *)
Theorem positive_invalidation_keeps_allocated_backing
    table queue live removed other :
  removed <= live ->
  other + table + queue + 2 * live - 2 * removed =
  other + table + queue + 2 * (live - removed).
Proof. lia. Qed.

Print Assumptions positive_invalidation_keeps_allocated_backing.
