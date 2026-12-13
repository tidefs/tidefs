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

(* Volume destroy has no destination; the same admission checks the source. *)
Definition may_destroy_volume (has_claim typed_volume recovered_same_volume : bool) :=
  activate_writer has_claim typed_volume true && recovered_same_volume.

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

Theorem destroy_requires_the_same_claimed_volume has_claim typed_volume recovered_same_volume :
  may_destroy_volume has_claim typed_volume recovered_same_volume = true ->
  has_claim = true /\ typed_volume = true /\ recovered_same_volume = true.
Proof. destruct has_claim, typed_volume, recovered_same_volume; cbn; intuition discriminate. Qed.

Print Assumptions no_writer_for_missing_or_wrong_kind.
Print Assumptions no_writer_for_invalid_destination.
Print Assumptions rename_requires_the_same_claimed_source_and_valid_destination.
Print Assumptions destroy_requires_the_same_claimed_volume.
