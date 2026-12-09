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
