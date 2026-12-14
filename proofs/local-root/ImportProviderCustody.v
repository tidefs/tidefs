(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The provider retains the lock on the exact published import inode until
   its I/O ends. Both clean removal and stale replacement require the
   conflicting exclusive lock. PID/claim eligibility is a separate input. *)
Definition may_replace (eligible : bool) (holders : nat) :=
  eligible && (holders =? 0).
Definition may_export (same_record : bool) (holders : nat) :=
  same_record && (holders =? 0).

Theorem no_takeover_with_live_provider eligible others :
  may_replace eligible (S others) = false.
Proof. unfold may_replace. now rewrite andb_false_r. Qed.

Theorem clean_export_requires_the_same_drained_record exact holders :
  may_export exact holders = true -> exact = true /\ holders = 0.
Proof. unfold may_export. rewrite andb_true_iff, Nat.eqb_eq. auto. Qed.

(* Refusal before activation can release the exact drained claim. Once
   activation starts, a refusal alone does not establish unchanged media. *)
Definition may_release_refused_import activation_started exact holders :=
  negb activation_started && may_export exact holders.

Theorem refused_import_release_requires_preflight_and_custody started exact holders :
  may_release_refused_import started exact holders = true <->
  started = false /\ exact = true /\ holders = 0.
Proof.
  unfold may_release_refused_import, may_export.
  now rewrite !andb_true_iff, negb_true_iff, Nat.eqb_eq.
Qed.

Print Assumptions refused_import_release_requires_preflight_and_custody.

(* An import request names the Pool, not just paths. The selected label
   and the label held for recovery must both identify that Pool. *)
Definition admits_requested_import (requested selected held : nat) :=
  (requested =? selected) && (selected =? held).

Theorem requested_import_requires_selected_and_held_identity requested selected held :
  admits_requested_import requested selected held = true <->
  requested = selected /\ selected = held.
Proof. unfold admits_requested_import. now rewrite andb_true_iff, !Nat.eqb_eq. Qed.

Print Assumptions requested_import_requires_selected_and_held_identity.

(* The completed import supplies its observed device intent-log count.
   A refusal supplies no count, not a successful observation of zero. *)
Definition import_reply_replay_count (completed : option nat) :=
  match completed with Some count => Some count | None => None end.

Theorem import_reply_preserves_replay_observation completed count :
  import_reply_replay_count completed = Some count <-> completed = Some count.
Proof. now destruct completed. Qed.

Print Assumptions import_reply_preserves_replay_observation.

Theorem releasing_one_provider_cannot_rearm_takeover eligible remaining :
  remaining <> 0 -> may_replace eligible remaining = false.
Proof. destruct remaining; [contradiction | intros _; apply no_takeover_with_live_provider]. Qed.

Theorem a_dead_owner_with_drained_io_can_be_replaced :
  may_replace true 0 = true.
Proof. reflexivity. Qed.

(* Discovery proposes a copy and state. Only the held member's selection
   under custody can validate those inputs to deferred admission. *)
Definition admits_singleton_label claimed proposed selected before_state held_state :=
  claimed && (proposed =? selected) && (before_state =? held_state).

Theorem singleton_admission_uses_current_copy_and_state claimed p s before held :
  admits_singleton_label claimed p s before held = true ->
  claimed = true /\ p = s /\ before = held.
Proof. unfold admits_singleton_label. now rewrite !andb_true_iff, !Nat.eqb_eq; tauto. Qed.

Print Assumptions singleton_admission_uses_current_copy_and_state.

(* Paths are diagnostics after a read-only inspection has admitted a
   descriptor. The interpreter gets its authority from that member. *)
Definition inspection_member claimed exported authenticated (retained _path_now : nat) :=
  if claimed && exported && authenticated then Some retained else None.

Theorem inspection_does_not_follow_replaced_path claimed exported authenticated retained later :
  inspection_member claimed exported authenticated retained later = Some retained ->
  forall path, inspection_member claimed exported authenticated retained path = Some retained.
Proof. intros Admitted path. exact Admitted. Qed.

Print Assumptions inspection_does_not_follow_replaced_path.

(* Synchronous maintenance has an exact claim and no mounted activation
   or recovery writeback. Release is reported separately from selection. *)
Definition admits_offline_move claimed exported settled authenticated :=
  claimed && exported && settled && authenticated.

Theorem offline_move_requires_exported_settled_authority claimed exported settled authenticated :
  admits_offline_move claimed exported settled authenticated = true ->
  claimed = true /\ exported = true /\ settled = true /\ authenticated = true.
Proof. unfold admits_offline_move. now rewrite !andb_true_iff; tauto. Qed.

Definition offline_move_result (selected released : bool) := (selected, released).

Theorem failed_release_preserves_reported_selection :
  offline_move_result true false = (true, false).
Proof. reflexivity. Qed.

Print Assumptions offline_move_requires_exported_settled_authority.
Print Assumptions failed_release_preserves_reported_selection.

(* A completed inspection can return a passing or failing verdict. Claim
   release determines command success independently of the verdict. *)
Definition offline_integrity_result (verdict : option bool) (released : bool) :=
  (verdict, match verdict with Some passed => passed && released | None => false end).

Theorem failed_release_preserves_completed_integrity_verdict passed :
  offline_integrity_result (Some passed) false = (Some passed, false).
Proof. now destruct passed. Qed.

Theorem offline_integrity_success_requires_pass_and_release verdict released :
  snd (offline_integrity_result verdict released) = true <->
  verdict = Some true /\ released = true.
Proof. destruct verdict as [[]|], released; cbn; intuition discriminate. Qed.

Print Assumptions failed_release_preserves_completed_integrity_verdict.
Print Assumptions offline_integrity_success_requires_pass_and_release.

(* A cancelled request can still own a worker and a terminal result that
   has not been collected. Collection, not cancellation, drops custody. *)
Inductive provider_phase := Running | Ready | Collected.

Definition reclaim_holders phase :=
  match phase with Running | Ready => 1 | Collected => 0 end.

Definition collect_reclaim phase (cancelled : bool) (quoted live : nat) :=
  match phase with
  | Ready => (Collected, negb cancelled && (quoted =? live))
  | _ => (phase, false)
  end.

Theorem cancelled_uncollected_reclaim_excludes_export exact phase :
  phase <> Collected -> may_export exact (reclaim_holders phase) = false.
Proof. destruct phase; simpl; intros; try contradiction; now destruct exact. Qed.

Theorem collect_running_keeps_custody quoted live cancelled :
  collect_reclaim Running cancelled quoted live = (Running, false).
Proof. reflexivity. Qed.

Theorem collect_cancelled_reclaim_never_returns_evidence quoted live :
  collect_reclaim Ready true quoted live = (Collected, false).
Proof. reflexivity. Qed.

Theorem collect_reclaim_evidence_is_for_the_exact_attempt phase cancelled quoted live :
  snd (collect_reclaim phase cancelled quoted live) = true ->
  phase = Ready /\ cancelled = false /\ quoted = live.
Proof.
  destruct phase, cancelled; simpl; try discriminate.
  intros E. apply Nat.eqb_eq in E. auto.
Qed.

Print Assumptions cancelled_uncollected_reclaim_excludes_export.
Print Assumptions collect_running_keeps_custody.
Print Assumptions collect_cancelled_reclaim_never_returns_evidence.
Print Assumptions collect_reclaim_evidence_is_for_the_exact_attempt.

(* Label status shares the diagnostic claim rule. Recoverability of a dead
   owner is not permission for an observation to replace its record. *)
Definition may_observe_labels (record : option nat) :=
  match record with None => true | Some _ => false end.

Theorem label_status_requires_a_vacant_record record :
  may_observe_labels record = true <-> record = None.
Proof. destruct record; cbn; intuition discriminate. Qed.

Print Assumptions label_status_requires_a_vacant_record.
