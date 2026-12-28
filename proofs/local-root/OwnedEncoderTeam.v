(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.
(* A worker running an independent assembly may use the complete paid
   executor, or a single shared seat; never claim an additional team. *)
Definition seats (occupied paid demand remaining : nat) :=
  if (occupied =? 0) && (paid <=? demand) && (paid <=? remaining)
  then paid else 1.
Theorem charged_before_dispatch n p d r : n < p -> 0 < d -> 0 < r ->
  0 < seats n p d r /\ n + seats n p d r <= p /\ seats n p d r <= r.
Proof. unfold seats. intros. destruct ((n =? 0) && (p <=? d) && (p <=? r)) eqn:Hgate.
 - rewrite !andb_true_iff, Nat.eqb_eq, !Nat.leb_le in Hgate. lia.
 - lia. Qed.
Theorem no_nested_wait n p d r : 1 < seats n p d r -> n = 0 /\ seats n p d r = p.
Proof. unfold seats. destruct ((n =? 0) && (p <=? d) && (p <=? r)) eqn:Hgate.
 - rewrite !andb_true_iff, Nat.eqb_eq in Hgate. tauto.
 - lia. Qed.
Theorem team_is_exclusive p d r : 1 < seats 0 p d r -> ~ seats 0 p d r < p.
Proof. intro H. pose proof (no_nested_wait _ _ _ _ H). lia. Qed.
Print Assumptions charged_before_dispatch.
Print Assumptions no_nested_wait.
Print Assumptions team_is_exclusive.

(* A refused attempt does not overwrite the original window demand. *)
Definition allowed demand active cap := Nat.min demand (cap - active).
Definition after_refusal (demand : nat) := demand.
Theorem transient_contention_does_not_reduce_next_demand demand active cap :
  allowed (after_refusal demand) active cap = allowed demand active cap.
Proof. reflexivity. Qed.
Theorem limits_count_active_seats demand active cap :
  active <= cap -> active + allowed demand active cap <= cap.
Proof.
  intro H. unfold allowed.
  pose proof (Nat.le_min_r demand (cap - active)). lia.
Qed.
Print Assumptions transient_contention_does_not_reduce_next_demand.
Print Assumptions limits_count_active_seats.
