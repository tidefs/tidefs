(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.PeanoNat Sorting.Permutation Lia.
Import ListNotations.

(* One exchange in the caller's existing scratch. The index guard avoids
   multiplication before establishing that the left child is in bounds. *)
Theorem left_child_in_bounds root end_ : root < end_ / 2 -> 2 * root + 1 < end_.
Proof. pose proof (Nat.div_mod end_ 2 ltac:(discriminate)). lia. Qed.

Theorem next_root_increases root : root < 2 * root + 1 /\ root < 2 * root + 2.
Proof. lia. Qed.

Section Exchanges.
Context {A : Type}.
Definition original (prefix middle suffix : list A) (a b : A) :=
  prefix ++ a :: middle ++ b :: suffix.
Definition exchanged (prefix middle suffix : list A) (a b : A) :=
  prefix ++ b :: middle ++ a :: suffix.

Theorem exchange_preserves_records prefix middle suffix a b :
  Permutation (original prefix middle suffix a b) (exchanged prefix middle suffix a b).
Proof.
  unfold original, exchanged. apply Permutation_app_head.
  transitivity (a :: b :: middle ++ suffix).
  - apply perm_skip, Permutation_sym, Permutation_middle.
  - transitivity (b :: a :: middle ++ suffix).
    + apply perm_swap.
    + apply perm_skip, Permutation_middle.
Qed.

Inductive heap_steps : list A -> list A -> Prop :=
| heap_done rows : heap_steps rows rows
| heap_exchange prefix middle suffix a b rows :
    heap_steps (exchanged prefix middle suffix a b) rows ->
    heap_steps (original prefix middle suffix a b) rows.

Theorem heap_preserves_records input output :
  heap_steps input output -> Permutation input output.
Proof.
  intro H. induction H; [reflexivity|].
  eapply Permutation_trans; [apply exchange_preserves_records | exact IHheap_steps].
Qed.
End Exchanges.
Print Assumptions left_child_in_bounds.
Print Assumptions next_root_increases.
Print Assumptions heap_preserves_records.
