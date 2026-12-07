(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One Pool writer owns a raw member. The member provides usable tail bytes
   after the terminator; the queue codec prices the whole candidate delta.
   The model abstracts the bytes of each row and assumes no intervening appends. *)
Record authority := {
  durable : nat;
  pending : nat;
  pending_bytes : nat;
}.

Definition admit (tail : nat) (before candidate : authority) : bool * authority :=
  if pending_bytes candidate <=? tail then (true, candidate) else (false, before).

Theorem no_space_does_not_stage tail before candidate :
  tail < pending_bytes candidate -> admit tail before candidate = (false, before).
Proof. unfold admit. intros H. apply Nat.leb_gt in H. now rewrite H. Qed.

Theorem rejection_preserves_prior_sync_budget tail before candidate :
  pending_bytes before <= tail ->
  pending_bytes (snd (admit tail before candidate)) <= tail.
Proof.
  unfold admit. destruct (pending_bytes candidate <=? tail) eqn:H; simpl.
  - intros _. now apply Nat.leb_le in H.
  - trivial.
Qed.

Theorem admission_does_not_publish_durable tail before candidate :
  durable before = durable candidate ->
  durable (snd (admit tail before candidate)) = durable before.
Proof. unfold admit. destruct (pending_bytes candidate <=? tail); simpl; congruence. Qed.
