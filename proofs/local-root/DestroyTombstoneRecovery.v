(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List.
Import ListNotations.

(* One row represents the selected Pool/member authority, plus whether an
   exact redundant copy carries a validated tombstone. Unrelated or invalid
   labels are not terminal evidence. Copy persistence and media enumeration
   are premises, not consequences of this model. *)
Inductive state := Exported | Active | Destroyed.
Definition select (predecessor : state) (exact_tombstone : bool) :=
  if exact_tombstone then Destroyed else predecessor.
Definition terminal (s : state) := match s with Destroyed => true | _ => false end.
Definition offline (s : state) := match s with Active => false | _ => true end.
Definition import_permitted states := negb (existsb terminal states).
Definition destroy_permitted states confirmed owns complete local :=
  confirmed && owns && complete && local && forallb offline states.

(* A preflight on the retained handles identifies valid copies belonging
   to another Pool. All copies are checked before either family is written. *)
Definition may_publish_destroyed (admitted supported layouts_valid : bool)
    (capacity_fits : list bool) (foreign : list bool) :=
  admitted && supported && layouts_valid && forallb (fun fits => fits) capacity_fits &&
  negb (existsb (fun copy => copy) foreign).

Theorem foreign_redundant_label_refuses_publication admitted supported layouts_valid capacity before after :
  may_publish_destroyed admitted supported layouts_valid capacity (before ++ true :: after) = false.
Proof.
  unfold may_publish_destroyed. rewrite existsb_app. simpl.
  rewrite orb_true_r. apply andb_false_r.
Qed.

Theorem unsupported_label_refuses_publication admitted layouts_valid capacity foreign :
  may_publish_destroyed admitted false layouts_valid capacity foreign = false.
Proof. unfold may_publish_destroyed. now rewrite andb_false_r. Qed.

Theorem invalid_label_layout_refuses_publication admitted supported capacity foreign :
  may_publish_destroyed admitted supported false capacity foreign = false.
Proof. unfold may_publish_destroyed. now rewrite andb_false_r. Qed.

Theorem shortened_member_refuses_publication admitted supported layouts_valid before after foreign :
  may_publish_destroyed admitted supported layouts_valid (before ++ false :: after) foreign = false.
Proof.
  unfold may_publish_destroyed. rewrite forallb_app. simpl. now rewrite andb_false_r, andb_false_r.
Qed.

(* Within a generation a redundant label must name the same member and
   index. This predicate does not change older topology handling. *)
Definition conflicting_member same_generation same_guid same_index :=
  same_generation && negb (same_guid && same_index).

Theorem same_generation_wrong_member_refuses_publication admitted supported layouts_valid capacity
    before after same_guid same_index :
  same_guid && same_index = false ->
  may_publish_destroyed admitted supported layouts_valid capacity
    (before ++ conflicting_member true same_guid same_index :: after) = false.
Proof.
  intro H. unfold conflicting_member. rewrite H.
  apply foreign_redundant_label_refuses_publication.
Qed.

Theorem other_generation_is_not_a_same_generation_conflict same_guid same_index :
  conflicting_member false same_guid same_index = false.
Proof. reflexivity. Qed.

Theorem one_matching_tombstone_fences_import before after s :
  import_permitted (before ++ select s true :: after) = false.
Proof.
  unfold import_permitted. rewrite existsb_app. simpl. now rewrite orb_true_r.
Qed.

Theorem terminal_label_is_never_an_import_fallback :
  select Exported true = Destroyed /\ select Active true = Destroyed.
Proof. auto. Qed.

Theorem full_confirmed_offline_roster_can_resume before after :
  forallb offline (before ++ after) = true ->
  destroy_permitted (before ++ Destroyed :: after) true true true true = true.
Proof.
  unfold destroy_permitted. simpl. repeat rewrite forallb_app. simpl. auto.
Qed.

Theorem resume_does_not_weaken_offline_admission states confirmed owns complete local :
  destroy_permitted states confirmed owns complete local = true ->
  confirmed = true /\ owns = true /\ complete = true /\ local = true /\
  forallb offline states = true.
Proof.
  unfold destroy_permitted. repeat rewrite andb_true_iff. intuition.
Qed.

Print Assumptions one_matching_tombstone_fences_import.
Print Assumptions terminal_label_is_never_an_import_fallback.
Print Assumptions full_confirmed_offline_roster_can_resume.
Print Assumptions resume_does_not_weaken_offline_admission.
Print Assumptions foreign_redundant_label_refuses_publication.
Print Assumptions unsupported_label_refuses_publication.
Print Assumptions invalid_label_layout_refuses_publication.
Print Assumptions shortened_member_refuses_publication.
Print Assumptions same_generation_wrong_member_refuses_publication.

(* Admission and publication are distinct. An attempt can leave a partial
   terminal label even though a verified retirement receipt is unavailable. *)
Inductive destroy_publication_report := RefusedBeforePublication | PublicationUnconfirmed | PublicationVerified.

Definition report_destroy_publication (admitted verified : bool) :=
  if admitted then
    if verified then PublicationVerified else PublicationUnconfirmed
  else RefusedBeforePublication.

Theorem unconfirmed_destroy_means_admitted_but_not_verified admitted verified :
  report_destroy_publication admitted verified = PublicationUnconfirmed <->
  admitted = true /\ verified = false.
Proof. destruct admitted, verified; cbn; intuition discriminate. Qed.

Print Assumptions unconfirmed_destroy_means_admitted_but_not_verified.

(* Claim cleanup is independent of label publication. Preserve the observed
   publication verdict, but issue a terminal receipt only after both pass. *)
Definition finish_destroy {failure : Type} admitted verified (release_error : option failure) :=
  let publication := report_destroy_publication admitted verified in
  (publication, release_error,
   match publication, release_error with PublicationVerified, None => true | _, _ => false end).

Theorem unconfirmed_destroy_retains_release_error_without_receipt
    {failure : Type} (release : failure) :
  finish_destroy true false (Some release) = (PublicationUnconfirmed, Some release, false).
Proof. reflexivity. Qed.

Print Assumptions unconfirmed_destroy_retains_release_error_without_receipt.

(* Report delivery cannot undo retirement or certify a failed operation.
   A failed sink leaves the original outcome available for stderr. *)
Definition deliver_destroy_report {outcome : Type} (observed : outcome)
    (completed written flushed : bool) :=
  if andb written flushed then (completed, None) else (false, Some observed).

Theorem failed_destroy_output_preserves_observed_outcome {outcome : Type}
    (observed : outcome) completed written flushed :
  written = false \/ flushed = false ->
  deliver_destroy_report observed completed written flushed = (false, Some observed).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_destroy_output_preserves_observed_outcome.
