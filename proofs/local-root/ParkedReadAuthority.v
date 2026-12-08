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

(* The idle protection walk mutates only its scratch cursor. Every step
   that may change the selected namespace or retire media revokes first. *)
Inductive idle_step := Plan | Handoff | Checkpoint.
Definition after_idle_step step (parked : bool) :=
  match step with Plan => parked | Handoff | Checkpoint => false end.

Theorem planning_keeps_read_admission parked : after_idle_step Plan parked = parked.
Proof. reflexivity. Qed.

Theorem reclaim_cannot_overlap_parked_admission step parked :
  step <> Plan -> after_idle_step step parked = false.
Proof. destruct step; simpl; congruence. Qed.
