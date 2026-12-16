(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The first lookup and destination validation use the retained read-only
   roster. Recovery cannot replace the source at the same path or make a
   previously valid destination authoritative without revalidation. *)
Definition activate_writer (has_claim typed_source valid_destination : bool) :=
  has_claim && typed_source && valid_destination.

Definition may_rename
    (has_claim typed_source valid_destination recovered_same_source recovered_valid_destination : bool) :=
  activate_writer has_claim typed_source valid_destination
    && recovered_same_source && recovered_valid_destination.

(* Read-only admission and the recovered writer both check snapshot protection. *)
Definition may_destroy_volume
    (has_claim typed_volume no_snapshots recovered_same_volume recovered_no_snapshots : bool) :=
  activate_writer has_claim typed_volume no_snapshots
    && recovered_same_volume && recovered_no_snapshots.

Theorem no_writer_for_missing_or_wrong_kind has_claim valid_destination :
  activate_writer has_claim false valid_destination = false.
Proof. destruct has_claim; reflexivity. Qed.

Theorem no_writer_for_invalid_destination has_claim typed_source :
  activate_writer has_claim typed_source false = false.
Proof. destruct has_claim, typed_source; reflexivity. Qed.

Theorem rename_requires_the_same_claimed_source_and_valid_destination
    has_claim typed_source valid_destination recovered_same_source recovered_valid_destination :
  may_rename has_claim typed_source valid_destination recovered_same_source recovered_valid_destination = true ->
  has_claim = true /\ typed_source = true /\ valid_destination = true /\
    recovered_same_source = true /\ recovered_valid_destination = true.
Proof.
  destruct has_claim, typed_source, valid_destination, recovered_same_source,
    recovered_valid_destination; cbn; intuition discriminate.
Qed.

Theorem no_writer_for_snapshot_protected_volume has_claim typed_volume :
  activate_writer has_claim typed_volume false = false.
Proof. apply no_writer_for_invalid_destination. Qed.

Theorem destroy_requires_the_same_claimed_volume
    has_claim typed_volume no_snapshots recovered_same_volume recovered_no_snapshots :
  may_destroy_volume has_claim typed_volume no_snapshots recovered_same_volume recovered_no_snapshots = true ->
  has_claim = true /\ typed_volume = true /\ no_snapshots = true /\
    recovered_same_volume = true /\ recovered_no_snapshots = true.
Proof.
  destruct has_claim, typed_volume, no_snapshots, recovered_same_volume,
    recovered_no_snapshots; cbn; intuition discriminate.
Qed.

Print Assumptions no_writer_for_missing_or_wrong_kind.
Print Assumptions no_writer_for_invalid_destination.
Print Assumptions rename_requires_the_same_claimed_source_and_valid_destination.

(* Report delivery is after the clean export. A failure at that boundary
   preserves the committed name for the stderr diagnostic, not a CLI success. *)
Definition deliver_rename_receipt {name : Type} (destination : name)
    (written flushed : bool) :=
  if written && flushed then (true, None) else (false, Some destination).

Theorem failed_rename_receipt_keeps_committed_destination {name : Type}
    (destination : name) written flushed :
  written = false \/ flushed = false ->
  deliver_rename_receipt destination written flushed = (false, Some destination).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_rename_receipt_keeps_committed_destination.
Print Assumptions no_writer_for_snapshot_protected_volume.
Print Assumptions destroy_requires_the_same_claimed_volume.

(* The selected edit, the label export, and claim cleanup are distinct.
   A failed release cannot make verified labels unverified or return success. *)
Definition finish_offline_edit (committed exported released : bool) :=
  (committed, exported, committed && exported && released).

Theorem failed_edit_claim_release_preserves_commit_and_export :
  finish_offline_edit true true false = (true, true, false).
Proof. reflexivity. Qed.

Theorem edit_refusal_with_failed_release_does_not_claim_commit :
  finish_offline_edit false true false = (false, true, false).
Proof. reflexivity. Qed.

Definition rename_cleanup_receipt {receipt : Type}
    (confirmed : option receipt) (requires_reopen exported released : bool) :=
  if requires_reopen || (exported && released) then None else confirmed.

Theorem failed_rename_cleanup_preserves_only_the_confirmed_edit
    {receipt : Type} (exact : receipt) exported released :
  exported && released = false ->
  rename_cleanup_receipt (Some exact) false exported released = Some exact /\
  rename_cleanup_receipt (Some exact) true exported released = None /\
  rename_cleanup_receipt (@None receipt) false exported released = None.
Proof. intro H. unfold rename_cleanup_receipt. rewrite H. repeat split. Qed.

Print Assumptions failed_edit_claim_release_preserves_commit_and_export.
Print Assumptions edit_refusal_with_failed_release_does_not_claim_commit.
Print Assumptions failed_rename_cleanup_preserves_only_the_confirmed_edit.
