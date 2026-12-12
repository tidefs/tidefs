(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* An admitted head is already checked. On the exclusive member, append a
   new value for each of the next slot's two raw keys, then publish head+1.
   Admission does not truncate the raw log; later records shadow old keys.
   A failed second barrier can expose old or new, but the live mount fences. *)
From Stdlib Require Import Arith List.
Section Resume.
Context {Entry : Type}.
Variable disk : nat -> Entry.
Variable head : nat.
Variable next : Entry.
Definition stage (i : nat) := if i =? head then next else disk i.
Definition selected (keys : nat -> Entry) (n : nat) := map keys (seq 0 n).

Theorem next_slot_is_not_selected : forall i, i < head -> stage i = disk i.
Proof.
  intros i H. unfold stage. destruct (i =? head) eqn:E; [|reflexivity].
  apply Nat.eqb_eq in E. subst i. now apply Nat.lt_irrefl in H.
Qed.

Theorem failed_publication_with_old_head_preserves_prefix :
  selected stage head = selected disk head.
Proof.
  unfold selected. apply map_ext_in. intros i H.
  apply in_seq in H as [_ H]. simpl in H. now apply next_slot_is_not_selected.
Qed.

Theorem advance_selects_replacement_not_abandoned_entry :
  selected stage (S head) = selected disk head ++ (next :: nil).
Proof.
  unfold selected. rewrite seq_S, map_app. simpl.
  change (selected stage head ++ (stage head :: nil) = selected disk head ++ (next :: nil)).
  rewrite failed_publication_with_old_head_preserves_prefix. unfold stage.
  now rewrite Nat.eqb_refl.
Qed.
End Resume.
Print Assumptions next_slot_is_not_selected.
Print Assumptions failed_publication_with_old_head_preserves_prefix.
Print Assumptions advance_selects_replacement_not_abandoned_entry.
