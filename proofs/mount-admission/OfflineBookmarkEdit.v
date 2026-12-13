(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Arith.PeanoNat.

Inductive row := Vacant | Bookmark | OtherSnapshotRecord.
Inductive edit := Create (source : row) | Delete.

Definition valid_edit (operation : edit) (destination : row) : bool :=
  match operation, destination with
  | Create Bookmark, Vacant | Create OtherSnapshotRecord, Vacant => true
  | Delete, Bookmark => true
  | _, _ => false
  end.

(* The selected root must authenticate under the held Pool claim. The writer
   checks the same catalog rules again on its recovered root. *)
Definition may_open_writer claim authenticated operation destination :=
  claim && authenticated && valid_edit operation destination.

Theorem no_writer_for_missing_source claim authenticated destination :
  may_open_writer claim authenticated (Create Vacant) destination = false.
Proof. destruct claim, authenticated, destination; reflexivity. Qed.

Theorem no_writer_for_occupied_destination claim authenticated source :
  may_open_writer claim authenticated (Create source) Bookmark = false /\
  may_open_writer claim authenticated (Create source) OtherSnapshotRecord = false.
Proof. destruct claim, authenticated, source; split; reflexivity. Qed.

Theorem delete_writer_needs_bookmark_and_authority claim authenticated destination :
  may_open_writer claim authenticated Delete destination = true ->
  claim = true /\ authenticated = true /\ destination = Bookmark.
Proof.
  destruct claim, authenticated, destination;
    cbn [may_open_writer valid_edit andb]; intuition discriminate.
Qed.

(* An admitted name and a valid recovered entry are not enough: the entry
   selected after recovery must have the same identity. *)
Definition may_edit_recovered claim authenticated operation destination
    (admitted recovered : nat) :=
  may_open_writer claim authenticated operation destination
  && Nat.eqb admitted recovered.

Theorem bookmark_edit_requires_admitted_identity
    claim authenticated operation destination admitted recovered :
  may_edit_recovered claim authenticated operation destination admitted recovered = true ->
  admitted = recovered.
Proof.
  unfold may_edit_recovered.
  intros H. apply andb_true_iff in H as [_ H]. now apply Nat.eqb_eq in H.
Qed.

Print Assumptions bookmark_edit_requires_admitted_identity.
Print Assumptions no_writer_for_missing_source.
Print Assumptions no_writer_for_occupied_destination.
Print Assumptions delete_writer_needs_bookmark_and_authority.
