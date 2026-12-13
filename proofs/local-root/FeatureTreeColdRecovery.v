(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The recovered V1 pointer is one complete selection. Model the synced
   dependency cut for any class, assuming one writer and disjoint slot keys.
   Pointer corruption or loss is delegated to the recorded Pool selection. *)
Section Publication.
Context {Class Tree : Type}.
Variable selected : Class -> bool.
Variable before : Class -> bool -> Tree.
Variable proposed : Class -> Tree.

Definition staged (durable : Class -> bool) (class : Class) (slot : bool) : Tree :=
  if durable class && Bool.eqb slot (negb (selected class))
  then proposed class
  else before class slot.

Theorem interrupted_tree_staging_preserves_selected_class durable class :
  staged durable class (selected class) = before class (selected class).
Proof. unfold staged. destruct (durable class), (selected class); reflexivity. Qed.

Theorem selecting_after_staged_tree_barrier_recovers_complete_candidate class :
  staged (fun _ => true) class (negb (selected class)) = proposed class.
Proof. unfold staged. destruct (selected class); reflexivity. Qed.
End Publication.

Print Assumptions interrupted_tree_staging_preserves_selected_class.
Print Assumptions selecting_after_staged_tree_barrier_recovers_complete_candidate.
