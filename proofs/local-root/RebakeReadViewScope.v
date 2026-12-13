(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* Identities stand for exact, non-reused bindings. An owner constructs the
   scope from authenticated source effects, not a nomination from a caller. *)
Record binding := Bind { owner : nat; dataset : nat; attempt : nat; inode : nat }.
Definition same_attempt a b :=
  (owner a =? owner b) && (dataset a =? dataset b) &&
  (attempt a =? attempt b) && (inode a =? inode b).

Record view := View { view_owner : nat; view_dataset : nat; view_inode : nat }.
Definition affected target v :=
  (view_dataset v =? dataset target) && (view_inode v =? inode target).

Inductive gate := Ordinary | Staging (target : binding) | Closed.

(* A step that can select or reuse is not eligible even if it is labeled
   staging. The owner proves [append_only] and [unchanged] per step. *)
Definition stage captured current append_only unchanged healthy :=
  if same_attempt captured current && append_only && unchanged && healthy
  then Staging captured else Closed.

Definition admit g v :=
  match g with
  | Ordinary => true
  | Staging target => (view_owner v =? owner target) && negb (affected target v)
  | Closed => false
  end.

Definition before_selector (_ : gate) := Closed.
Definition after_fault (_ : gate) := Closed.

(* The owner verifies births before it withdraws views. A refused attempt
   never enters the selector, even if it is otherwise ready to issue. *)
Definition issue_selection g births_current admitted :=
  if births_current && admitted then before_selector g else g.

Theorem stale_birth_preserves_existing_admission g admitted v :
  admit (issue_selection g false admitted) v = admit g v.
Proof. reflexivity. Qed.

Theorem admitted_selection_still_closes_every_view g v :
  admit (issue_selection g true true) v = false.
Proof. reflexivity. Qed.

Print Assumptions stale_birth_preserves_existing_admission.
Print Assumptions admitted_selection_still_closes_every_view.

Lemma exact_attempt a b : same_attempt a b = true -> a = b.
Proof.
  destruct a, b. unfold same_attempt. simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[[-> ->] ->] ->]. reflexivity.
Qed.

Theorem scoped_stage_requires_exact_effects captured current append_only unchanged healthy target :
  stage captured current append_only unchanged healthy = Staging target ->
  captured = target /\ current = target /\
  append_only = true /\ unchanged = true /\ healthy = true.
Proof.
  unfold stage.
  destruct (same_attempt captured current && append_only && unchanged && healthy) eqn:E;
    [|discriminate]. intros [= <-]. rewrite !andb_true_iff in E.
  destruct E as [[[Same Append] Unchanged] Healthy].
  apply exact_attempt in Same. subst current. now repeat split.
Qed.

Theorem foreign_attempt_cannot_keep_views captured current append_only unchanged healthy :
  attempt captured <> attempt current -> stage captured current append_only unchanged healthy = Closed.
Proof.
  intro H. apply Nat.eqb_neq in H. unfold stage, same_attempt.
  now rewrite H, !andb_false_r.
Qed.

Theorem unknown_or_wide_effects_cannot_keep_views captured current healthy :
  stage captured current false true healthy = Closed /\
  stage captured current true false healthy = Closed.
Proof. unfold stage; now rewrite !andb_false_r. Qed.

Theorem moved_inode_cannot_acquire_a_new_pin target v :
  view_dataset v = dataset target -> view_inode v = inode target ->
  admit (Staging target) v = false.
Proof. intros D I. simpl. unfold affected. now rewrite D, I, !Nat.eqb_refl, andb_false_r. Qed.

Theorem unrelated_view_can_pin_during_exact_stage target v :
  view_owner v = owner target -> view_dataset v = dataset target -> view_inode v <> inode target ->
  admit (stage target target true true true) v = true.
Proof.
  intros O D I. apply Nat.eqb_neq in I. unfold stage, same_attempt. rewrite !Nat.eqb_refl.
  simpl. unfold affected. now rewrite O, D, I, !Nat.eqb_refl.
Qed.

Theorem selector_and_fault_close_admission g v :
  admit (before_selector g) v = false /\ admit (after_fault g) v = false.
Proof. split; reflexivity. Qed.

(* Gate reopening alone cannot resurrect a removed view. The owner must
   separately create a new binding from a selected and installed root. *)
Definition new_view_allowed settled installed fenced := settled && installed && negb fenced.
Definition pin_existing (present : bool) g v := present && admit g v.

Theorem reopening_does_not_restore_stale_slots v : pin_existing false Ordinary v = false.
Proof. reflexivity. Qed.

Theorem new_view_requires_install_and_unfenced_owner settled installed fenced :
  new_view_allowed settled installed fenced = true ->
  settled = true /\ installed = true /\ fenced = false.
Proof. unfold new_view_allowed. rewrite !andb_true_iff, negb_true_iff. tauto. Qed.

(* The provider's lease is separate from view admission and withdrawal. *)
Definition release_pin (terminal collected : bool) := terminal && collected.
Theorem closing_admission_cannot_release_an_active_pin g v collected :
  admit (after_fault g) v = false /\ release_pin false collected = false.
Proof. split; reflexivity. Qed.

Print Assumptions scoped_stage_requires_exact_effects.
Print Assumptions foreign_attempt_cannot_keep_views.
Print Assumptions unknown_or_wide_effects_cannot_keep_views.
Print Assumptions moved_inode_cannot_acquire_a_new_pin.
Print Assumptions unrelated_view_can_pin_during_exact_stage.
Print Assumptions selector_and_fault_close_admission.
Print Assumptions reopening_does_not_restore_stale_slots.
Print Assumptions new_view_requires_install_and_unfenced_owner.
Print Assumptions closing_admission_cannot_release_an_active_pin.

(* The current dataset root alone cannot admit a replacement. A sibling
   publication can invalidate the wider Pool capture while that root is
   unchanged. Test the capture under the same owner as withdrawal. *)
Definition selection_gate (capture_current evidence_current admitted : bool) g :=
  if capture_current && evidence_current && admitted then before_selector g else g.

Theorem stale_pool_capture_preserves_gate evidence_current admitted g :
  selection_gate false evidence_current admitted g = g.
Proof. reflexivity. Qed.

Theorem current_admitted_selection_closes_gate g v :
  admit (selection_gate true true true g) v = false.
Proof. reflexivity. Qed.

Print Assumptions stale_pool_capture_preserves_gate.
Print Assumptions current_admitted_selection_closes_gate.

(* One charge belongs to the view, not to its handles. A reader admitted
   before withdrawal may still hold the view; withdrawal only closes entry. *)
Inductive Residence := Parked (readers : nat) | Withdrawn (other_readers : nat) | Gone.
Definition charge weight state := match state with Gone => 0 | _ => weight end.
Definition reserve_view used cap weight :=
  if Nat.leb (used + weight) cap then Parked 0 else Gone.
Definition join_read state :=
  match state with Parked readers => Some (Parked (S readers)) | _ => None end.
Definition withdraw state :=
  match state with Parked 0 => Gone | Parked (S n) => Withdrawn n | _ => state end.
Definition finish_read state :=
  match state with
  | Parked (S n) => Parked n
  | Withdrawn 0 => Gone
  | Withdrawn (S n) => Withdrawn n
  | _ => state
  end.

Theorem reserve_keeps_ceiling used cap weight :
  used <= cap -> used + charge weight (reserve_view used cap weight) <= cap.
Proof.
  intro Held. unfold reserve_view. destruct (Nat.leb _ _) eqn:E; simpl.
  - now apply Nat.leb_le in E.
  - now rewrite Nat.add_0_r.
Qed.

Theorem refusal_has_no_view used cap weight :
  cap < used + weight -> join_read (reserve_view used cap weight) = None.
Proof. intro Full. apply Nat.leb_gt in Full. now unfold reserve_view; rewrite Full. Qed.

Theorem withdrawal_preserves_read_charge weight n :
  join_read (withdraw (Parked (S n))) = None /\
  charge weight (withdraw (Parked (S n))) = weight.
Proof. split; reflexivity. Qed.

Theorem last_reader_releases_withdrawn_view weight :
  charge weight (finish_read (withdraw (Parked 1))) = 0.
Proof. reflexivity. Qed.

Print Assumptions reserve_keeps_ceiling.
Print Assumptions refusal_has_no_view.
Print Assumptions withdrawal_preserves_read_charge.
Print Assumptions last_reader_releases_withdrawn_view.
