(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Zero in the initial budget means unlimited. Zero remaining in a
   bounded dimension means no next grant. Time is a soft per-tick hint. *)
Definition depleted initial remaining := (0 <? initial) && (remaining =? 0).
Definition exhausted items bytes left_items left_bytes :=
  depleted items left_items || depleted bytes left_bytes.

Definition share remaining peers :=
  if remaining =? 0 then 0 else Nat.max 1 (remaining / peers).

Theorem exhausted_dimension_stops_dispatch i b ri rb :
  (0 < i /\ ri = 0) \/ (0 < b /\ rb = 0) -> exhausted i b ri rb = true.
Proof.
  unfold exhausted, depleted. rewrite orb_true_iff, !andb_true_iff,
    !Nat.ltb_lt, !Nat.eqb_eq. tauto.
Qed.

Theorem dispatched_bounded_share_is_positive_and_fits initial remaining peers :
  0 < initial -> 0 < peers -> depleted initial remaining = false ->
  0 < share remaining peers /\ share remaining peers <= remaining.
Proof.
  intros Initial Peers Open. destruct remaining as [|r].
  - unfold depleted in Open.
    apply Nat.ltb_lt in Initial. rewrite Initial in Open. discriminate.
  - unfold share. simpl Nat.eqb. split.
    + pose proof (Nat.le_max_l 1 (S r / peers)). lia.
    + apply Nat.max_lub; [lia|]. rewrite <- (Nat.div_1_r (S r)) at 2.
      apply Nat.div_le_compat_l. lia.
Qed.

Theorem a_compliant_tick_preserves_credit initial remaining peers spent :
  0 < initial -> 0 < peers -> remaining <= initial ->
  depleted initial remaining = false -> spent <= share remaining peers ->
  spent + (remaining - spent) = remaining.
Proof.
  intros Init Peers Room Open Used.
  pose proof (dispatched_bounded_share_is_positive_and_fits _ _ _ Init Peers Open).
  lia.
Qed.

Theorem clamping_a_positive_share_keeps_it_positive_and_bounded stage_share remaining :
  0 < stage_share -> 0 < remaining ->
  0 < Nat.min stage_share remaining /\ Nat.min stage_share remaining <= remaining.
Proof. intros. split; [apply Nat.min_glb; lia|apply Nat.le_min_r]. Qed.

(* A checkpoint holds totals for the job lifetime, not a tick receipt. *)
Definition tick_delta before after := after - before.

Theorem tick_charges_only_new_progress before spent :
  tick_delta before (before + spent) = spent.
Proof. unfold tick_delta. lia. Qed.

Theorem resumed_ticks_do_not_charge_the_old_prefix checkpoint first second :
  tick_delta checkpoint (checkpoint + first) +
  tick_delta (checkpoint + first) (checkpoint + first + second) = first + second.
Proof. now rewrite !tick_charges_only_new_progress. Qed.

Theorem exhausted_job_does_not_repeat_last_charge total :
  tick_delta total total = 0.
Proof. unfold tick_delta. lia. Qed.
