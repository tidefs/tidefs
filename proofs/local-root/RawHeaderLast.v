(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

Record Frame := frame { leading : bool; exact_tail : bool }.
Definition complete f := leading f && exact_tail f.
Fixpoint prefix (fs : list Frame) : nat :=
  match fs with
  | [] => 0
  | f :: rest => if complete f then S (prefix rest) else 0
  end.

Theorem complete_later_tail_is_hidden_after_frontier_refill f rest :
  complete f = true -> prefix (f :: frame false true :: rest) = 1.
Proof. simpl; now intros ->. Qed.

Theorem complete_later_frame_behind_gap_is_discovered_after_refill a rest :
  complete a = true ->
  prefix (frame false false :: frame true true :: rest) = 0 /\
  prefix (a :: frame true true :: rest) = 2 + prefix rest.
Proof. simpl; now intros ->. Qed.

Definition may_install_header terminal compared predecessor :=
  terminal && compared && predecessor.

Theorem earlier_unresolved_blocks_header terminal compared :
  may_install_header terminal compared false = false.
Proof. unfold may_install_header; apply andb_false_r. Qed.

Print Assumptions complete_later_tail_is_hidden_after_frontier_refill.
Print Assumptions complete_later_frame_behind_gap_is_discovered_after_refill.
Print Assumptions earlier_unresolved_blocks_header.
