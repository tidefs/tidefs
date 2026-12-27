(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The caller has already checked exact member geometry and rounded the
   available suffix down. The logical append floor buys no detached bytes. *)
Definition carve free floor capacity := Nat.min (free - floor) capacity.
Definition may_fold free floor capacity grant := grant <=? carve free floor capacity.
Definition low_water grant runway := if 4 * grant <=? runway then 4 else 1.

Theorem one_grant_never_uses_the_append_floor free floor capacity grant :
  0 < grant -> may_fold free floor capacity grant = true ->
  grant <= carve free floor capacity /\ floor + carve free floor capacity <= free.
Proof.
  unfold may_fold, carve. intros P H. apply Nat.leb_le in H.
  pose proof (Nat.le_min_l (free - floor) capacity). lia.
Qed.

Theorem tight_successor_is_ready_at_its_own_watermark grant runway :
  grant <= runway -> runway < 4 * grant ->
  low_water grant runway = 1 /\ low_water grant runway * grant <= runway.
Proof.
  unfold low_water. intros Fits Tight.
  rewrite (proj2 (Nat.leb_gt _ _) Tight). split; [reflexivity|lia].
Qed.

Theorem full_successor_keeps_the_four_grant_watermark grant runway :
  4 * grant <= runway -> low_water grant runway = 4.
Proof. unfold low_water. intro Enough. now rewrite (proj2 (Nat.leb_le _ _) Enough). Qed.

(* Under an unfenced owner an admitted detached grant consumes a delta
   slot before issue. Running a maintenance turn is an external premise,
   not a consequence of this admission predicate. *)
Theorem pending_grants_do_not_cross_the_selected_delta_bound selected held limit :
  selected + held < limit -> selected + S held <= limit.
Proof. lia. Qed.

Print Assumptions one_grant_never_uses_the_append_floor.
Print Assumptions tight_successor_is_ready_at_its_own_watermark.
Print Assumptions full_successor_keeps_the_four_grant_watermark.
Print Assumptions pending_grants_do_not_cross_the_selected_delta_bound.

(* Whole alignment units after the existing reserve and stop. A single
   placement must still fit. Only a smaller donation can change hands. *)
Definition shared (spare cap grant : nat) :=
  Nat.min (Nat.min spare cap) (Nat.max grant (spare / 2)).

Theorem shared_same_refusal spare cap grant :
  grant <= shared spare cap grant <-> grant <= Nat.min spare cap.
Proof. unfold shared. lia. Qed.

Theorem shared_preserves_paid_floor free floor cap grant :
  floor <= free ->
  floor + shared (free - floor) cap grant <= free /\
  shared (free - floor) cap grant <= cap.
Proof. unfold shared. lia. Qed.

Theorem shared_keeps_append_peer spare cap grant :
  grant * 2 <= spare -> 2 * shared spare cap grant <= spare.
Proof. unfold shared. pose proof (Nat.div_mod spare 2 ltac:(lia)). lia. Qed.

Theorem shared_single_grant spare cap grant :
  grant <= Nat.min spare cap -> spare < grant * 2 ->
  shared spare cap grant = grant.
Proof. unfold shared. pose proof (Nat.div_mod spare 2 ltac:(lia)). lia. Qed.

Print Assumptions shared_same_refusal.
Print Assumptions shared_preserves_paid_floor.
Print Assumptions shared_keeps_append_peer.
Print Assumptions shared_single_grant.
