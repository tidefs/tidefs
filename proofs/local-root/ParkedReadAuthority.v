(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Acquisition and checkpoint compare/exchange the same state. A reader
   claims the idle generation it captured; checkpoint can only advance an
   idle generation. The generation does not wrap and only the owner can
   capture a new one. *)
Section Parked.
  Variable captured current : nat.
  Variable busy : bool.

  Definition accepts := Nat.eqb captured current && negb busy.
  Definition writer_advances := negb busy.

  Theorem old_plan_rejected_after_checkpoint :
    captured <= current -> Nat.eqb captured (S current) = false.
  Proof. intros. apply Nat.eqb_neq. lia. Qed.

  Theorem busy_reader_prevents_reuse : busy = true -> writer_advances = false.
  Proof. unfold writer_advances. intros ->. reflexivity. Qed.

  Theorem read_requires_captured_generation : accepts = true -> captured = current.
  Proof. unfold accepts. intros H. apply andb_true_iff in H as [E _]. now apply Nat.eqb_eq. Qed.
End Parked.
