(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat.

(* One view is published after a completed owner turn. Data being edited by
   an in-flight turn is private; only the publisher can change the view. *)
Record Space := pair { used : nat; available : nat }.
Definition View := nat -> option Space.
Definition publish (completed : bool) (old next : View) :=
  if completed then next else old.
Definition read (mounted : bool) (view : View) (dataset : nat) :=
  if mounted then view dataset else None.

Theorem writer_in_flight_cannot_change_report mounted old private_view dataset :
  read mounted (publish false old private_view) dataset = read mounted old dataset.
Proof. reflexivity. Qed.

Theorem first_read_sees_complete_pair view dataset space :
  view dataset = Some space -> read true view dataset = Some space.
Proof. exact (fun H => H). Qed.

Theorem completed_turn_replaces_view old next dataset :
  read true (publish true old next) dataset = next dataset.
Proof. reflexivity. Qed.

Theorem detached_is_unknown view dataset : read false view dataset = None.
Proof. reflexivity. Qed.

Theorem a_read_does_not_substitute_another_dataset view dataset space :
  read true view dataset = Some space -> view dataset = Some space.
Proof. exact (fun H => H). Qed.
