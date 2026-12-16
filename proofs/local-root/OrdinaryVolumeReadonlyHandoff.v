(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
Require Import NativeSerialHandoff.

(* The held writable owner compares the current index before publication.
   A location here stands for the exact identity, sequence and address;
   equality does not authenticate media or authorize retiring a live birth. *)
Section Handoff.
Context {Key Location : Type}.
Record view := { selected : frontier; current : Key -> option Location }.
Definition choose_view (before after : view) (phase : publication) :=
  match phase with Before => before | FirstCopy | BothCopies => after end.

Theorem cut_preserves_selected_receipt_root_and_birth before after phase :
  receipt (selected before) = receipt (selected after) ->
  root (selected before) = root (selected after) ->
  next_birth (selected before) = next_birth (selected after) ->
  selected (choose_view before after phase) = selected before.
Proof.
  intros R T N.
  pose proof (conversion_preserves_view_and_never_credits_a_split
    (selected before) (selected after) phase R T N) as [E _].
  now destruct phase.
Qed.

Theorem cut_does_not_change_any_current_location before after phase :
  (forall key, current before key = current after key) ->
  forall key, current (choose_view before after phase) key = current before key.
Proof. intros E key; destruct phase; simpl; auto. Qed.
End Handoff.

(* Timeout or I/O uncertainty is not a success or a clean exported label.
   No-fit before staging leaves the original selection, and can release
   normally. A completed inventory is not itself a native disk claim. *)
Inductive checkpoint_result := Refused | OutcomeUnknown | Settled.
Definition clean_release result :=
  match result with OutcomeUnknown => false | _ => true end.
Definition success result label_exported :=
  match result with Settled => label_exported | _ => false end.

Theorem uncertain_outcome_never_reports_clean_release label_exported :
  clean_release OutcomeUnknown = false /\ success OutcomeUnknown label_exported = false.
Proof. now split. Qed.

Theorem operator_success_requires_both_confirmations result label_exported :
  success result label_exported = true -> result = Settled /\ label_exported = true.
Proof. destruct result; simpl; intuition discriminate. Qed.

(* A repeat handoff starts from a verified inventory and its appended
   suffix. Staging excludes both plus all retained record ranges, not
   just the records listed in the successor. Each predicate describes
   byte locations in the currently selected predecessor. *)
Definition repeat_predecessor metadata_start metadata_end append_start stop header retained x :=
  contains metadata_start metadata_end x \/ contains append_start (stop + header) x \/ retained x.

Theorem repeat_staging_preserves_predecessor
    metadata_start metadata_end append_start stop header retained stage_start stage_end :
  (stage_end <= metadata_start \/ metadata_end <= stage_start) ->
  (stage_end <= append_start \/ stop + header <= stage_start) ->
  (forall x, retained x -> ~ contains stage_start stage_end x) ->
  forall x, repeat_predecessor metadata_start metadata_end append_start stop header retained x ->
    ~ contains stage_start stage_end x.
Proof.
  unfold repeat_predecessor, contains.
  intros M A R x [H | [H | H]]; try now apply R.
  - destruct M; lia.
  - destruct A; lia.
Qed.

Print Assumptions cut_preserves_selected_receipt_root_and_birth.
Print Assumptions repeat_staging_preserves_predecessor.
Print Assumptions cut_does_not_change_any_current_location.
Print Assumptions uncertain_outcome_never_reports_clean_release.
Print Assumptions operator_success_requires_both_confirmations.
