(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

(* The allocated inode table already owns retained unlinked files. Paths and
   link counts are not inputs to a file OPEN for an already resolved node. *)
Inductive kind := File | Directory.
Inductive reply := NoEntry | IsDirectory | Opened (inode : nat).
Definition body_table := nat -> nat.

Definition open_file (allocated : nat -> option kind) (bodies : body_table)
    (requested : nat) (truncate : bool) : reply * body_table :=
  match allocated requested with
  | None => (NoEntry, bodies)
  | Some Directory => (IsDirectory, bodies)
  | Some File =>
      (Opened requested,
       if truncate then fun i => if Nat.eqb requested i then 0 else bodies i
       else bodies)
  end.

Theorem open_truncates_only_requested_inode :
  forall allocated bodies requested sibling,
    allocated requested = Some File -> requested <> sibling ->
    let '(result, next) := open_file allocated bodies requested true in
    result = Opened requested /\ next requested = 0 /\ next sibling = bodies sibling.
Proof.
  intros allocated bodies requested sibling Hlive Hdistinct.
  unfold open_file. rewrite Hlive, Nat.eqb_refl.
  apply Nat.eqb_neq in Hdistinct. now rewrite Hdistinct.
Qed.

Theorem missing_or_directory_preserves_bodies :
  forall allocated bodies requested truncate,
    allocated requested <> Some File ->
    snd (open_file allocated bodies requested truncate) = bodies.
Proof.
  intros allocated bodies requested truncate Hnot.
  unfold open_file. destruct (allocated requested) as [[|]|]; simpl; congruence.
Qed.

Theorem read_open_preserves_bodies :
  forall allocated bodies requested,
    snd (open_file allocated bodies requested false) = bodies.
Proof. intros. unfold open_file. now destruct (allocated requested) as [[|]|]. Qed.

Print Assumptions open_truncates_only_requested_inode.
Print Assumptions missing_or_directory_preserves_bodies.
Print Assumptions read_open_preserves_bodies.

Inductive inode_observation := Live (size : nat) | Absent | IoFailure.

Definition select_attributes (live : inode_observation) (saved_at_unlink : option nat)
    : inode_observation :=
  match live, saved_at_unlink with
  | Absent, Some size => Live size
  | _, _ => live
  end.

Theorem removed_name_cannot_mask_live_attrs_or_io :
  forall size saved,
    select_attributes (Live size) saved = Live size /\
    select_attributes IoFailure saved = IoFailure.
Proof. intros. split; reflexivity. Qed.

Theorem saved_attrs_are_only_for_absence :
  forall live saved, select_attributes live saved <> live -> live = Absent.
Proof. intros [size| |] saved H; cbn in H; congruence. Qed.

Print Assumptions removed_name_cannot_mask_live_attrs_or_io.
Print Assumptions saved_attrs_are_only_for_absence.
