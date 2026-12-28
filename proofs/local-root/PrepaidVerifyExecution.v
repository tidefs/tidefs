(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive Turn := Ordinary | Return.
Definition other (t : Turn) := match t with Ordinary => Return | Return => Ordinary end.
Definition runnable (preferred : Turn) (ordinary owed : bool) : option Turn :=
  match ordinary, owed with
  | true, true => Some preferred | true, false => Some Ordinary
  | false, true => Some Return | false, false => None
  end.
Definition enqueue (prepaid ordinary_room : bool) := prepaid || ordinary_room.
Definition keep_controller (running queued tickets : bool) := running || queued || tickets.

Theorem prepaid_ignores_full_ingress : enqueue true false = true.
Proof. reflexivity. Qed.
Theorem ordinary_does_not_borrow_return_quota : enqueue false false = false.
Proof. reflexivity. Qed.
Theorem admitted_transfer_keeps_controller : keep_controller false false true = true.
Proof. reflexivity. Qed.
Theorem both_runnable_take_turns t :
  runnable t true true = Some t /\ runnable (other t) true true = Some (other t).
Proof. destruct t; split; reflexivity. Qed.
Theorem prepaid_does_not_wait_for_ordinary : forall t, runnable t false true = Some Return.
Proof. reflexivity. Qed.
