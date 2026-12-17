(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* A retained snapshot prevents entering volume release, irrespective of how
   the operator requested deletion. The live owner reports this same gate. *)
Definition admits_volume_release (_force has_snapshot : bool) := negb has_snapshot.

Theorem retained_snapshot_refuses_volume_release force :
  admits_volume_release force true = false.
Proof. reflexivity. Qed.

Inductive reachability := Selected | Held | Unreachable.
Inductive disposition := Keep | Park | Retire.
Definition classify reach :=
  match reach with Selected => Keep | Held => Park | Unreachable => Retire end.

Fixpoint prefix (limit : nat) (rows : list reachability) : list disposition :=
  match limit, rows with
  | S remaining, head :: tail =>
      match classify head with Park => [] | step => step :: prefix remaining tail end
  | _, _ => []
  end.

Theorem no_advance_past_held limit head tail :
  length (prefix limit (head ++ Held :: tail)) <= length head.
Proof.
  revert head. induction limit; intros [|r rest]; simpl; try lia.
  destruct r; simpl; try lia; specialize (IHlimit rest); lia.
Qed.

Theorem retires_only_unreachable limit rows i :
  nth_error (prefix limit rows) i = Some Retire ->
  nth_error rows i = Some Unreachable.
Proof.
  revert rows i. induction limit; intros [|r rows] [|i] H; simpl in *;
    try discriminate; destruct r; simpl in *; eauto; discriminate.
Qed.

Definition published_cursor old (done : list disposition) funded exact selected :=
  if funded && exact && selected then old + length done else old.

Theorem refusal_keeps_cursor old done funded exact :
  published_cursor old done funded exact false = old.
Proof. unfold published_cursor. now rewrite andb_false_r. Qed.

Theorem no_advance_with_partial_retirement old done :
  published_cursor old done true false true = old.
Proof. reflexivity. Qed.

Theorem retry_after_durable_absence_advances_once old done :
  published_cursor (published_cursor old done true true false) done true true true =
  old + length done.
Proof. reflexivity. Qed.

Theorem exact_membership_progress_bound old limit rows :
  published_cursor old (prefix limit rows) true true true <= old + limit.
Proof.
  unfold published_cursor; simpl.
  assert (bound : forall budget input, length (prefix budget input) <= budget).
  { induction budget as [|budget IH]; intros input.
    - simpl; lia.
    - destruct input as [|r input]; [simpl; lia|].
      destruct r; simpl; try lia; pose proof (IH input); lia. }
  apply Nat.add_le_mono_l, bound.
Qed.

(* The inventory may omit only an exact unreachable pair. Its selection
   does not advance the cursor: the independently selected root does. *)
Definition omit (rows : list reachability) (i : nat) exact selected :=
  match nth_error rows i with
  | Some Unreachable => exact && selected
  | _ => false
  end.

Theorem no_omission_of_a_held_or_selected_row rows i r exact selected :
  nth_error rows i = Some r -> r <> Unreachable ->
  omit rows i exact selected = false.
Proof. unfold omit; intros H Hsafe; rewrite H; destruct r; tauto. Qed.

Theorem no_omission_on_inventory_refusal rows i exact :
  omit rows i exact false = false.
Proof. unfold omit. destruct (nth_error rows i) as [[]|]; simpl;
  try reflexivity; now rewrite andb_false_r. Qed.

Theorem inventory_alone_does_not_acknowledge old done inventory_selected :
  published_cursor old done true inventory_selected false = old.
Proof. apply refusal_keeps_cursor. Qed.

Theorem exact_absent_replay_after_inventory_selection old done :
  published_cursor (published_cursor old done true true false) done true true true =
  old + length done.
Proof. apply retry_after_durable_absence_advances_once. Qed.

(* A completed cursor is a cleanup ticket, not a read dependency.
   Omitting its exact plan and removing the cursor are separate selections. *)
Definition completed_plan_omission (next count : nat) exact protected inventory_selected :=
  (next =? count) && exact && negb protected && inventory_selected.

Definition keep_cleanup_ticket funded exact_absent root_selected :=
  negb (funded && exact_absent && root_selected).

Theorem completed_plan_omission_requires_finished_exact_unheld next count exact protected selected :
  completed_plan_omission next count exact protected selected = true ->
  next = count /\ exact = true /\ protected = false /\ selected = true.
Proof.
  unfold completed_plan_omission. repeat rewrite andb_true_iff.
  now rewrite Nat.eqb_eq, negb_true_iff, !and_assoc.
Qed.

Theorem completed_plan_inventory_cut_is_replayable count :
  completed_plan_omission count count true false true = true /\
  keep_cleanup_ticket true true false = true /\
  keep_cleanup_ticket true true true = false.
Proof. unfold completed_plan_omission. now rewrite Nat.eqb_refl. Qed.

Theorem completed_plan_cleanup_cannot_ack_unfunded_or_unverified funded absent selected :
  keep_cleanup_ticket funded absent selected = false ->
  funded = true /\ absent = true /\ selected = true.
Proof. unfold keep_cleanup_ticket. destruct funded, absent, selected; simpl; intros; try discriminate; auto. Qed.

Print Assumptions completed_plan_omission_requires_finished_exact_unheld.
Print Assumptions completed_plan_inventory_cut_is_replayable.
Print Assumptions completed_plan_cleanup_cannot_ack_unfunded_or_unverified.

Print Assumptions no_advance_past_held.
Print Assumptions retires_only_unreachable.
Print Assumptions refusal_keeps_cursor.
Print Assumptions no_advance_with_partial_retirement.
Print Assumptions retry_after_durable_absence_advances_once.
Print Assumptions exact_membership_progress_bound.
Print Assumptions no_omission_of_a_held_or_selected_row.
Print Assumptions no_omission_on_inventory_refusal.
Print Assumptions inventory_alone_does_not_acknowledge.
Print Assumptions exact_absent_replay_after_inventory_selection.

(* On writable reopen only, exceeding the foreground scan may select a
   larger complete scan. None is exhaustion, not a proof of absence. *)
Definition protection_view (may_retry : bool) (foreground administrative : option (list reachability)) :=
  match foreground with
  | Some rows => Some rows
  | None => if may_retry then administrative else None
  end.

Definition resumed_prefix may_retry small large limit :=
  match protection_view may_retry small large with
  | Some rows => prefix limit rows
  | None => []
  end.

Theorem no_retirement_without_complete_scan retry large limit :
  protection_view retry None large = None -> resumed_prefix retry None large limit = [].
Proof. unfold resumed_prefix. intros ->. reflexivity. Qed.

Theorem large_scan_uses_same_funded_retirement rows limit i old funded exact selected :
  nth_error (resumed_prefix true None (Some rows) limit) i = Some Retire ->
  nth_error rows i = Some Unreachable /\
  (funded = false ->
   published_cursor old (resumed_prefix true None (Some rows) limit) funded exact selected = old).
Proof. unfold resumed_prefix, protection_view. intros H. split.
  - exact (retires_only_unreachable limit rows i H).
  - now intros ->.
Qed.

Print Assumptions no_retirement_without_complete_scan.
Print Assumptions large_scan_uses_same_funded_retirement.

(* The larger scan is an import-time alternative for a raw singleton,
   including without grants. In other layouts retain the grant-only retry. *)
Definition retry_release_scan writable_reopen singleton held_grant :=
  writable_reopen && (singleton || held_grant).

Theorem no_larger_scan_online singleton held_grant :
  retry_release_scan false singleton held_grant = false.
Proof. reflexivity. Qed.

Theorem singleton_reopen_reuses_funded_prefix rows limit old exact selected :
  published_cursor old
    (resumed_prefix (retry_release_scan true true false) None (Some rows) limit)
    false exact selected = old.
Proof. reflexivity. Qed.

Print Assumptions no_larger_scan_online.
Print Assumptions singleton_reopen_reuses_funded_prefix.
