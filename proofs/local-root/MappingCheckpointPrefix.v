(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* Inputs describe the exact checked append and the existing selector.
   No relationship between a device flush and these facts is assumed. *)
Definition seal (readback : bool) (planned seen : nat) : bool :=
  readback && Nat.eqb planned seen.
Definition open_successor (verified selected : bool) := verified && selected.

Theorem visible_prefix_was_checked readback planned seen selected :
  open_successor (seal readback planned seen) selected = true ->
  readback = true /\ planned = seen /\ selected = true.
Proof.
  unfold open_successor, seal.
  intros H. apply andb_true_iff in H as [S C].
  apply andb_true_iff in S as [R B].
  apply Nat.eqb_eq in B. auto.
Qed.

Theorem seal_does_not_select readback planned seen :
  open_successor (seal readback planned seen) false = false.
Proof. unfold open_successor. apply andb_false_r. Qed.

(* The owner lends a debit-only balance to the builder, then the seal
   must pay from the remainder. The bound is in independent units:
   apply it to request count and framed bytes. *)
From Stdlib Require Import Lia.
Definition debit (available cost : nat) : option nat :=
  if cost <=? available then Some (available - cost) else None.
Definition admit_prefix (available verify_cost seal_cost : nat) : option nat :=
  match debit available verify_cost with
  | None => None
  | Some rest => debit rest seal_cost
  end.

Theorem one_balance_covers_checks_and_seal available checks issue rest :
  admit_prefix available checks issue = Some rest ->
  available = checks + issue + rest.
Proof.
  unfold admit_prefix, debit.
  destruct (checks <=? available) eqn:C; try discriminate.
  destruct (issue <=? available - checks) eqn:I; try discriminate.
  apply Nat.leb_le in C, I. intros H. inversion H. lia.
Qed.

Corollary short_balance_has_no_seal available checks issue :
  available < checks + issue -> admit_prefix available checks issue = None.
Proof.
  intros Small. destruct (admit_prefix available checks issue) eqn:A; auto.
  apply one_balance_covers_checks_and_seal in A. lia.
Qed.

Print Assumptions one_balance_covers_checks_and_seal.
Print Assumptions short_balance_has_no_seal.

(* An authenticated envelope consumes part of that same balance. Failure
   at any debit cannot be mistaken for an issue grant. *)
Definition admit_selected_prefix (current authenticated : bool)
    (available envelope checks issue : nat) : option nat :=
  if current && authenticated then
    match debit available envelope with
    | Some rest => admit_prefix rest checks issue
    | None => None
    end
  else None.

Theorem admitted_envelope_and_seal_conserve current authenticated available envelope checks issue rest :
  admit_selected_prefix current authenticated available envelope checks issue = Some rest ->
  current = true /\ authenticated = true /\ available = envelope + checks + issue + rest.
Proof.
  unfold admit_selected_prefix.
  destruct (current && authenticated) eqn:A; try discriminate.
  unfold debit at 1.
  destruct (envelope <=? available) eqn:E; try discriminate.
  intros H. apply andb_true_iff in A as [C G].
  apply Nat.leb_le in E.
  apply one_balance_covers_checks_and_seal in H.
  split; [exact C|]. split; [exact G|]. lia.
Qed.

Print Assumptions admitted_envelope_and_seal_conserve.

(* Planning a pointer from a receipt cannot stand in for the one retained
   payload verification that precedes the seal. *)
Definition seal_with_retained_receipt (planned checked : nat)
    (frame_ok readback_ok : bool) : bool :=
  frame_ok && seal readback_ok planned checked.

Theorem retained_receipt_alone_cannot_seal planned checked readback :
  seal_with_retained_receipt planned checked false readback = false.
Proof. reflexivity. Qed.

Theorem retained_seal_checks_the_planned_receipt planned checked frame readback :
  seal_with_retained_receipt planned checked frame readback = true ->
  frame = true /\ readback = true /\ planned = checked.
Proof.
  unfold seal_with_retained_receipt, seal.
  rewrite !andb_true_iff. intros [F [R B]].
  apply Nat.eqb_eq in B. auto.
Qed.

Print Assumptions retained_seal_checks_the_planned_receipt.

(* On a settled raw singleton both live slots must be absent. A split
   pair is not empty. A refused identity cannot become a different one
   in the same attempt. *)
Definition exact_vacancy (settled payload receipt : bool) : bool :=
  settled && negb payload && negb receipt.
Definition one_identity (tx : nat) (vacant : bool) : option nat :=
  if vacant then Some tx else None.

Theorem one_identity_requires_empty_slots tx admitted settled payload receipt :
  one_identity tx (exact_vacancy settled payload receipt) = Some admitted ->
  admitted = tx /\ settled = true /\ payload = false /\ receipt = false.
Proof.
  unfold one_identity, exact_vacancy.
  destruct settled, payload, receipt; simpl; intros E; try discriminate.
  now inversion E.
Qed.

Print Assumptions one_identity_requires_empty_slots.

(* The fused builder has no content fallback. An unplanned nonempty
   inode needs matching clean inode authority and its prior signed rows. *)
Definition signed_content_admitted (planned clean exact_inode inherited_rows : bool) :=
  planned || (clean && exact_inode && inherited_rows).

Theorem unplanned_content_requires_signed_inheritance clean exact_inode inherited_rows :
  signed_content_admitted false clean exact_inode inherited_rows = true ->
  clean = true /\ exact_inode = true /\ inherited_rows = true.
Proof.
  unfold signed_content_admitted. simpl. rewrite !andb_true_iff. tauto.
Qed.

Print Assumptions unplanned_content_requires_signed_inheritance.

(* Conservatively price one metadata object per inode, directory, snapshot and
   map, plus a superblock and an inline manifest. The fused prefix
   reserves its remaining four names separately. *)
Definition draft_fits (cap inodes dirs snaps maps : nat) : bool :=
  inodes + dirs + snaps + maps + 2 + 4 <=? cap.

Theorem admitted_draft_objects_fit cap inodes dirs snaps maps actual :
  draft_fits cap inodes dirs snaps maps = true ->
  actual <= inodes + dirs + snaps + maps + 2 -> actual + 4 <= cap.
Proof. unfold draft_fits. intros B A. apply Nat.leb_le in B. lia. Qed.

Print Assumptions admitted_draft_objects_fit.

(* The fused prefix and selecting pair occupy adjacent ranges in one
   append window. The physical recovery and predecessor reserve stays
   outside both. Neither a short selector grant nor a stage-only window
   admits prefix issue. *)
Definition funded_selection (spent root held free : nat) (selector_credit : bool) :=
  selector_credit && (spent + root + held <=? free).

Theorem combined_admission_preserves_hold spent root held free grant :
  funded_selection spent root held free grant = true ->
  grant = true /\ root + held <= free - spent.
Proof.
  unfold funded_selection. rewrite andb_true_iff.
  intros [G F]. apply Nat.leb_le in F. split; auto; lia.
Qed.

Print Assumptions combined_admission_preserves_hold.

(* The process-cut cases have either two intact predecessor normals or
   one intact successor normal and its prepared witness. The witness
   alone cannot replace two intact predecessor normals. This model does
   not predict what a storage device retains after a power cut. *)
Definition owner_cut_choice (prefix_verified prepared first_normal : bool) :=
  prefix_verified && prepared && first_normal.

Theorem no_normal_no_selection prefix prepared :
  owner_cut_choice prefix prepared false = false.
Proof. unfold owner_cut_choice. apply andb_false_r. Qed.

Theorem visible_successor_requires_preparation prefix prepared :
  owner_cut_choice prefix prepared true = true -> prefix = true /\ prepared = true.
Proof. unfold owner_cut_choice. rewrite andb_true_r, andb_true_iff. auto. Qed.

Print Assumptions no_normal_no_selection.
Print Assumptions visible_successor_requires_preparation.

(* One unit changes owner. An old frame remains live if any unchanged
   unit still refers to it; this says nothing about snapshot custody. *)
From Stdlib Require Import Lists.List.
Import ListNotations.
Definition kept_units (before after : list nat) := before ++ after.
Definition old_frame_unused frame before after :=
  negb (existsb (Nat.eqb frame) (kept_units before after)).

Theorem removed_old_frame_has_no_unchanged_unit frame before after :
  old_frame_unused frame before after = true ->
  ~ In frame (kept_units before after).
Proof.
  unfold old_frame_unused. intros H I. apply negb_true_iff in H.
  assert (E : existsb (Nat.eqb frame) (kept_units before after) = true).
  { apply existsb_exists. exists frame. split; auto using Nat.eqb_refl. }
  rewrite E in H. discriminate.
Qed.

Print Assumptions removed_old_frame_has_no_unchanged_unit.
