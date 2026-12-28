(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.

Inductive Edit (A : Type) := Keep | Replace (next : option A).
Arguments Keep {A}.
Arguments Replace {A} _.
Definition apply_edit {A} (old : option A) (edit : Edit A) :=
  match edit with Keep => old | Replace next => next end.
Definition wire_row {A} (old : option A) (edit : Edit A) (reserved : nat) :=
  option_map (fun row => (row, reserved)) (apply_edit old edit).
Definition funded {A} (row : option A) (reserved : nat) :=
  match row with Some _ => true | None => reserved =? 0 end.

Theorem amount_only_keeps_identity A (row : A) next :
  wire_row (Some row) Keep next = Some (row, next).
Proof. reflexivity. Qed.
Theorem unowned_amount_cannot_settle A (old : option A) reserved :
  funded (apply_edit old (Replace None)) reserved = true -> reserved = 0.
Proof. simpl. intros H. now apply Nat.eqb_eq in H. Qed.
Theorem deletion_does_not_emit A (old : option A) :
  wire_row old (Replace None) 0 = None.
Proof. reflexivity. Qed.
