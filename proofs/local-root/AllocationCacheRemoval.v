(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.PeanoNat.

(* The live allocation map is derived. Retained roots use a separate map.
   Rollback can restore an inode without restoring its cache; a miss then
   takes the existing receipt-verification path. *)
Definition dispose (removed : bool) (inode : nat) (live : nat -> option nat) :=
  fun key => if removed && (inode =? key) then None else live key.

Theorem unlinked_but_retained_inode_keeps_map inode live :
  dispose false inode live inode = live inode.
Proof. reflexivity. Qed.

Theorem removed_inode_cannot_supply_cached_allocation inode live :
  dispose true inode live inode = None.
Proof. unfold dispose. now rewrite Nat.eqb_refl. Qed.

Theorem removing_an_inode_preserves_its_neighbors inode key live :
  inode <> key -> dispose true inode live key = live key.
Proof. intro H. unfold dispose. apply Nat.eqb_neq in H. now rewrite H. Qed.

Print Assumptions unlinked_but_retained_inode_keeps_map.
Print Assumptions removed_inode_cannot_supply_cached_allocation.
Print Assumptions removing_an_inode_preserves_its_neighbors.
