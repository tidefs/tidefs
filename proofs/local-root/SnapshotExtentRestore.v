(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Lia.
Import ListNotations.
Section Restore.
(* Each interval is from the authenticated snapshot of this dataset. Pool
   selection, exact interval decoding and sibling accounting are trusted here. *)
Inductive extent := Data (len:nat) | Unwritten (len:nat).
Fixpoint grant (m:list extent) : nat := match m with
 | [] => 0 | Data _ :: xs => grant xs | Unwritten n :: xs => n + grant xs end.
Record view := { extents : list extent; reserved : nat }.
Definition coherent (v:view) := reserved v = grant (extents v).
Definition restore (old:view) (snap:list extent) (peers budget:nat) : view :=
 if Nat.leb (peers + grant snap) budget then Build_view snap (grant snap) else old.
Theorem selected_exact old snap peers budget : peers + grant snap <= budget ->
 extents (restore old snap peers budget) = snap /\ reserved (restore old snap peers budget) = grant snap.
Proof. intro H; unfold restore; apply Nat.leb_le in H; rewrite H; auto. Qed.
Theorem refusal_unchanged old snap peers budget : budget < peers + grant snap ->
 restore old snap peers budget = old.
Proof. intro H; unfold restore; apply Nat.leb_gt in H; rewrite H; reflexivity. Qed.
Theorem no_split_view old snap peers budget : coherent old -> coherent (restore old snap peers budget).
Proof. unfold restore; destruct (Nat.leb _ _); auto; intro; reflexivity. Qed.
End Restore.

Section ClosedRollback.
(* The namespace gate proves that zero-link rows have no incoming edge.
   A retained captured root owns these rows independently of its projection. *)
Record captured_inode := { link_count : nat; file_extents : list extent }.
Definition rollback_inodes := filter (fun inode => negb (Nat.eqb (link_count inode) 0)).
Definition rollback_grant captured := grant (flat_map file_extents (rollback_inodes captured)).

Theorem rollback_keeps_exactly_linked_rows captured inode :
  In inode (rollback_inodes captured) <-> In inode captured /\ link_count inode <> 0.
Proof.
  unfold rollback_inodes. rewrite filter_In, Bool.negb_true_iff, Nat.eqb_neq.
  reflexivity.
Qed.

Theorem captured_open_unlink_cannot_raise_rollback_grant captured inode :
  link_count inode = 0 -> rollback_grant (inode :: captured) = rollback_grant captured.
Proof. intro H. unfold rollback_grant, rollback_inodes. cbn. now rewrite H. Qed.
End ClosedRollback.
