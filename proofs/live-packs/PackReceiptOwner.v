(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.PeanoNat Lists.List.

(* The marker is an observation at each handoff, not a lock against future
   changes. A refusal keeps the authoritative member and the linked inode. *)
Definition within_ceiling observed ceiling := observed <=? ceiling.

Definition accept verified same_cut admitted observed hard_limit ceiling :=
  verified && same_cut && (admitted =? observed) && within_ceiling hard_limit ceiling.

Definition publish same_cut accepted admitted observed hard_limit ceiling :=
  accepted && same_cut && (admitted =? observed) && within_ceiling hard_limit ceiling.

Theorem drift_after_link_refuses_receipt verified same_cut admitted observed hard_limit ceiling :
  admitted <> observed -> accept verified same_cut admitted observed hard_limit ceiling = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold accept. now rewrite H, andb_false_r. Qed.

Theorem drift_after_accept_refuses_placement same_cut accepted admitted observed hard_limit ceiling :
  admitted <> observed -> publish same_cut accepted admitted observed hard_limit ceiling = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold publish. now rewrite H, andb_false_r. Qed.

Theorem raised_limit_after_link_refuses_receipt verified same_cut admitted ceiling hard_limit :
  ceiling < hard_limit ->
  accept verified same_cut admitted admitted hard_limit ceiling = false.
Proof. intro H. unfold accept, within_ceiling. rewrite Nat.eqb_refl.
  now rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r.
Qed.

Theorem raised_limit_after_accept_refuses_placement same_cut accepted admitted ceiling hard_limit :
  ceiling < hard_limit ->
  publish same_cut accepted admitted admitted hard_limit ceiling = false.
Proof. intro H. unfold publish, within_ceiling. rewrite Nat.eqb_refl.
  now rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r.
Qed.

(* Directory inheritance is not the observed charge of the linked inode. *)
Definition accept_charged verified same_cut admitted observed hard_limit ceiling
    expected_project actual_project expected_group actual_group :=
  accept verified same_cut admitted observed hard_limit ceiling &&
  ((expected_project =? actual_project) && (expected_group =? actual_group)).

Theorem wrong_linked_charge_refuses_receipt
    verified same_cut admitted observed hard_limit ceiling
    expected_project actual_project expected_group actual_group :
  expected_project <> actual_project \/ expected_group <> actual_group ->
  accept_charged verified same_cut admitted observed hard_limit ceiling
    expected_project actual_project expected_group actual_group = false.
Proof.
  intros [H|H]; apply Nat.eqb_neq in H; unfold accept_charged; rewrite H.
  - now rewrite andb_false_r.
  - now rewrite !andb_false_r.
Qed.

Print Assumptions wrong_linked_charge_refuses_receipt.
Print Assumptions drift_after_link_refuses_receipt.
Print Assumptions drift_after_accept_refuses_placement.
Print Assumptions raised_limit_after_link_refuses_receipt.
Print Assumptions raised_limit_after_accept_refuses_placement.

Definition matches_charge (expected observed : nat * nat) :=
  (fst expected =? fst observed) && (snd expected =? snd observed).

(* One observed charge per pinned pack, not one per frame. A receipt's
   earlier observation does not stand in for the installation observation. *)
Definition publish_charged same_cut accepted admitted observed hard_limit ceiling
    expected charges :=
  publish same_cut accepted admitted observed hard_limit ceiling &&
  List.forallb (matches_charge expected) charges.

Theorem published_placement_has_every_observed_charge
    same_cut accepted admitted observed hard_limit ceiling expected charges actual :
  publish_charged same_cut accepted admitted observed hard_limit ceiling expected charges = true ->
  List.In actual charges -> actual = expected.
Proof.
  intros Published InCharges. unfold publish_charged in Published.
  apply andb_true_iff in Published as [_ All].
  apply List.forallb_forall with (x := actual) in All; [|exact InCharges].
  unfold matches_charge in All. apply andb_true_iff in All as [Project Group].
  apply Nat.eqb_eq in Project. apply Nat.eqb_eq in Group.
  destruct expected, actual; simpl in *; congruence.
Qed.

Print Assumptions published_placement_has_every_observed_charge.

(* Mandatory destination checks cannot be replaced by an uncached export
   when another owner holds the directory. Identity alone does not require
   a worker when its optional destination is busy. *)
Definition bypass_busy follow mirror hard_ceiling owner_required :=
  follow && negb mirror && negb (hard_ceiling || owner_required).

Theorem busy_with_required_hard_ceiling_refuses follow mirror owner_required :
  bypass_busy follow mirror true owner_required = false.
Proof. now destruct follow, mirror. Qed.

Theorem optional_local_follow_may_bypass_busy :
  bypass_busy true false false false = true.
Proof. reflexivity. Qed.

Print Assumptions busy_with_required_hard_ceiling_refuses.
Print Assumptions optional_local_follow_may_bypass_busy.

(* An installed receipt can outlive the quota observation that admitted it.
   Starting a mirror attempt rechecks the directory and exact pinned charge.
   This is not a lock against later quota edits or remote allocation. *)
Definition mirror_start running verified admitted observed hard_limit ceiling expected actual :=
  running && verified && (admitted =? observed) && within_ceiling hard_limit ceiling &&
  matches_charge expected actual.

Theorem mirror_refuses_raised_limit running verified admitted observed hard_limit ceiling expected actual :
  ceiling < hard_limit ->
  mirror_start running verified admitted observed hard_limit ceiling expected actual = false.
Proof.
  intro H. unfold mirror_start, within_ceiling.
  rewrite (proj2 (Nat.leb_gt _ _) H). now rewrite !andb_false_r.
Qed.

Theorem mirror_requires_pinned_charge running verified admitted observed hard_limit ceiling expected actual :
  mirror_start running verified admitted observed hard_limit ceiling expected actual = true ->
  expected = actual.
Proof.
  unfold mirror_start, matches_charge. intros H.
  apply andb_true_iff in H as [_ H]. apply andb_true_iff in H as [P G].
  apply Nat.eqb_eq in P. apply Nat.eqb_eq in G. destruct expected, actual; simpl in *; congruence.
Qed.

Print Assumptions mirror_refuses_raised_limit.
Print Assumptions mirror_requires_pinned_charge.
