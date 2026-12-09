(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Require Import RawCheckpointWindow.

(* The member offers one barrier for both sets of staged writes. Its I/O
   contract: a successful barrier makes every preceding write durable.
   Metadata and copied frames are checked separately after that barrier;
   either failure prevents the first selector write. Before selection all
   staged addresses must be outside the predecessor's held extents. *)
Section Staging.
  Variable held : list extent.
  Variable copies metadata : extent.

  Theorem staging_does_not_change_predecessor x :
    avoids held copies -> avoids held metadata ->
    (covers copies x \/ covers metadata x) ->
    ~ exists old, In old held /\ covers old x.
  Proof.
    intros C M [Copy|Meta].
    - exact (reserve_preserves_predecessor held copies x C Copy).
    - exact (reserve_preserves_predecessor held metadata x M Meta).
  Qed.
End Staging.

Inductive handoff := BeforeBarrier | BeforeFirstSelector | AfterFirstSelector | AfterBothSelectors.
Definition selectable phase :=
  match phase with AfterFirstSelector | AfterBothSelectors => True | _ => False end.
Definition can_append phase := phase = AfterBothSelectors.

Definition advance (written durable copies_match metadata_match : bool) :=
  if written && durable then
    if copies_match && metadata_match then AfterFirstSelector else BeforeFirstSelector
  else BeforeBarrier.

Theorem selection_requires_the_whole_durable_verified_stage written durable copies_match metadata_match :
  selectable (advance written durable copies_match metadata_match) ->
  written = true /\ durable = true /\ copies_match = true /\ metadata_match = true.
Proof. destruct written, durable, copies_match, metadata_match; simpl; tauto. Qed.

Theorem one_verified_selector_does_not_grant_append :
  ~ can_append AfterFirstSelector.
Proof. discriminate. Qed.

Print Assumptions staging_does_not_change_predecessor.
Print Assumptions selection_requires_the_whole_durable_verified_stage.
Print Assumptions one_verified_selector_does_not_grant_append.
