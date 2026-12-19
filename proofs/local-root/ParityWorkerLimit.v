(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

Definition ceiling pool node cpu := Nat.min (Nat.min pool node) cpu.
Definition target demand pool node cpu := Nat.min demand (ceiling pool node cpu).
Definition retained old cap := if old <=? cap then old else 0.

Theorem admitted_target_is_bounded demand pool node cpu :
  target demand pool node cpu <= demand /\
  target demand pool node cpu <= pool /\
  target demand pool node cpu <= node /\
  target demand pool node cpu <= cpu.
Proof.
  unfold target, ceiling.
  pose proof (Nat.le_min_l demand (Nat.min (Nat.min pool node) cpu)).
  pose proof (Nat.le_min_r demand (Nat.min (Nat.min pool node) cpu)).
  pose proof (Nat.le_min_l (Nat.min pool node) cpu).
  pose proof (Nat.le_min_r (Nat.min pool node) cpu).
  pose proof (Nat.le_min_l pool node). pose proof (Nat.le_min_r pool node). lia.
Qed.

(* Retirement has joined every old worker before it returns zero. The
   successor doesn't start until that join completes. *)
Theorem applying_ceiling_retires_excess old cap : retained old cap <= cap.
Proof.
  unfold retained. destruct (old <=? cap) eqn:E; [now apply Nat.leb_le in E|lia].
Qed.

(* Each probe is an exact reservation. Refusal restores the available
   Pool and node slots before the next probe. This models stable capacity;
   a live probe may race peers but cannot succeed without owning its slots. *)
Definition can_reserve pool_free node_free width :=
  (width <=? pool_free) && (width <=? node_free).
Fixpoint probe_width (remaining pool_free node_free : nat) : option nat :=
  match remaining with
  | 0 => None
  | S rest =>
      if can_reserve pool_free node_free (S remaining) then Some (S remaining)
      else probe_width rest pool_free node_free
  end.

Definition choose_width largest := probe_width (pred largest).

Lemma probe_width_bounds remaining pool_free node_free width :
  probe_width remaining pool_free node_free = Some width ->
  2 <= width /\ width <= S remaining /\ width <= pool_free /\ width <= node_free.
Proof.
  induction remaining as [|rest IH]; [discriminate|].
  cbn [probe_width]. destruct (can_reserve pool_free node_free (S (S rest))) eqn:E.
  - intros [= <-]. unfold can_reserve in E.
    apply Bool.andb_true_iff in E. destruct E as [P N].
    apply Nat.leb_le in P, N. lia.
  - intros H. specialize (IH H). lia.
Qed.

Theorem admitted_width_owns_both_budgets max_width pool_free node_free width :
  choose_width max_width pool_free node_free = Some width ->
  2 <= width /\ width <= max_width /\ width <= pool_free /\ width <= node_free.
Proof.
  destruct max_width; unfold choose_width; cbn [pred]; [discriminate|].
  apply probe_width_bounds.
Qed.

Theorem inline_when_node_cannot_offer_a_pair requested pool_free node_free :
  node_free < 2 -> choose_width requested pool_free node_free = None.
Proof.
  intros Small. destruct (choose_width requested pool_free node_free) eqn:E; [|reflexivity].
  pose proof (admitted_width_owns_both_budgets _ _ _ _ E). lia.
Qed.

Example two_free_workers_can_serve_a_four_worker_request :
  choose_width 4 4 2 = Some 2.
Proof. reflexivity. Qed.
