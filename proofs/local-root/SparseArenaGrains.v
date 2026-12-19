(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The cold validator has checked the selected tree and every live or
   retained reference and retirement. Held also covers uncollected trim
   or WRITE custody, including lost terminal status. These predicates are
   over grain numbers, not on-disk frames. *)
Definition free (limit : nat) (occupied held : nat -> bool) (g : nat) :=
  (g <? limit) && negb (occupied g || held g).

Theorem granted_grain_excludes_selected_and_held limit occupied held g :
  free limit occupied held g = true ->
  g < limit /\ occupied g = false /\ held g = false.
Proof.
  unfold free. rewrite andb_true_iff, Nat.ltb_lt, negb_true_iff, orb_false_iff.
  tauto.
Qed.

(* A gap between successive occupied rows, or between an endpoint and
   the next row, can be represented by one half-open interval. No credit
   comes from outside authenticated geometry. *)
Theorem cold_gap_equals_its_free_members limit lo hi occupied g :
  lo <= g < hi -> hi <= limit ->
  (forall n, lo <= n < hi -> occupied n = false) ->
  free limit occupied (fun _ => false) g = true.
Proof.
  intros Inside Bound Empty. unfold free.
  rewrite Empty by exact Inside. apply andb_true_iff. split; [apply Nat.ltb_lt; lia|reflexivity].
Qed.

Definition set_at (f : nat -> bool) x value n := if n =? x then value else f n.

Theorem placing_preserves_exclusion_across_selection limit occupied held g :
  free limit occupied (set_at held g true) g = false /\
  free limit (set_at occupied g true) (set_at held g false) g = false.
Proof. unfold free, set_at. rewrite Nat.eqb_refl. destruct (g <? limit), (occupied g); auto. Qed.

Theorem retirement_needs_selection_and_terminal_custody limit occupied held g :
  free limit (set_at occupied g true) held g = false /\
  free limit (set_at occupied g false) (set_at held g true) g = false /\
  (g < limit -> free limit (set_at occupied g false) (set_at held g false) g = true).
Proof.
  unfold free, set_at. rewrite Nat.eqb_refl.
  destruct (g <? limit) eqn:E; simpl; repeat split; auto.
  intros InBounds. now apply Nat.ltb_lt in InBounds; rewrite InBounds in E.
Qed.

Theorem a_point_edit_preserves_unrelated_free_grains l occ held target g a h :
  g <> target -> free l (set_at occ target a) (set_at held target h) g = free l occ held g.
Proof. intros Different. unfold free, set_at. now apply Nat.eqb_neq in Different; rewrite Different. Qed.
