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
