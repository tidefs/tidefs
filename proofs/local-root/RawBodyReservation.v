(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.

Record extent := Extent { first : nat; limit : nat }.
Definition covers r byte := first r <= byte /\ byte < limit r.
Definition disjoint a b := limit a <= first b \/ limit b <= first a.

(* Admit while only the owner can change geometry. While that range is
   held, the planner must treat it as occupied. Installation checks again,
   including reservations admitted after planning. No assumption that the
   old append window or a tentative plan still describes all live holds. *)
Theorem held_body_survives_checkpoint body old_append descriptor copies next_append byte :
  disjoint body old_append ->
  disjoint body descriptor ->
  Forall (disjoint body) copies ->
  disjoint body next_append ->
  covers body byte ->
  ~ covers old_append byte /\ ~ covers descriptor byte /\
  Forall (fun copy => ~ covers copy byte) copies /\ ~ covers next_append byte.
Proof.
  intros Old Metadata Copies Next Held.
  assert (Safe : forall r, disjoint body r -> ~ covers r byte)
    by (unfold disjoint, covers in *; intros; lia).
  repeat split; try now apply Safe.
  induction Copies; constructor; auto.
Qed.

Print Assumptions held_body_survives_checkpoint.

(* The recovered member need not know which body is selected before its
   first control append. Quarantine the containing arena until the selected
   allocation map has been checked and loaded. *)
Definition within body arena := first arena <= first body /\ limit body <= limit arena.

Theorem recovered_control_cannot_touch_a_selected_body arena body control byte :
  within body arena -> disjoint arena control -> covers body byte -> ~ covers control byte.
Proof. unfold within, disjoint, covers. lia. Qed.

Print Assumptions recovered_control_cannot_touch_a_selected_body.

Theorem reopened_reuse_preserves_retained_births live retained candidate byte :
  Forall (disjoint candidate) (live ++ retained) -> covers candidate byte ->
  Forall (fun old => ~ covers old byte) (live ++ retained).
Proof.
  intros Separate Reused.
  induction Separate as [|old rest Outside _ IH]; constructor; auto.
  unfold disjoint, covers in *; lia.
Qed.

Print Assumptions reopened_reuse_preserves_retained_births.
